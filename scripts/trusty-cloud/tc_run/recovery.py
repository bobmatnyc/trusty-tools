"""The coder's change, read whole, and its copy outside the container (#14479).

Why: a stop removes the container by the deadline, also when the last save is slow or hangs, and the container had the only
copy of the change.
What: `read` gets the change against the pinned tree with a private index and object folder, so the coder's work tree,
index and repository stay as they are. The answer ends with the patch's own git hash: one that is cut, or has no such
end, is an error, and an empty patch with it means "no changes". One over `PATCH_LIMIT` is an error too: the container
does not send it, and the driver stops reading there. `Copier` puts a copy in `recovered.diff` in the run
directory while the run lives; only a whole one replaces the last. `settle` records a run whose change was not saved at
its end as failed, with what was recovered, how old it is and where it is.
Test: `tests.test_recovery`.
"""
# #14479: recovery.

from __future__ import annotations

import hashlib
import re
import subprocess
import time
from typing import TYPE_CHECKING, Any

from .gate import RunEnding, TooLarge
from .nodes import Node, NodeError
from .rundir import RunDir, now_iso, parse_iso, write_atomic

if TYPE_CHECKING:
    from .agent import Agent

COPY_EVERY_S = 15.0
COPY_REST = 4               # and at least this many times as long as the last copy took
COPY_LIMIT_S = 300.0
# Bytes. The driver holds about three copies of a patch in memory, and two files on disk; see README, "Copies of the change".
PATCH_LIMIT = 64 * 1024 * 1024
END_MAX = 200               # more than the last line, with two sha256 ids
# `cp -p`: git compares a file's time with its index file's, to see a change that kept the size.
READ_SCRIPT = (
    "set -e; cd {w}; d=$(mktemp -d); trap 'rm -rf \"$d\"' EXIT; g=$(git rev-parse --absolute-git-dir); "
    'mkdir "$d/o"; cp -p "$g/index" "$d/i"; '
    'export GIT_INDEX_FILE="$d/i" GIT_OBJECT_DIRECTORY="$d/o" GIT_ALTERNATE_OBJECT_DIRECTORIES="$g/objects"; '
    'nice -n 19 git add -A; t=$(git write-tree); nice -n 19 git diff --cached --binary BASE > "$d/p"; '
    's=$(($(wc -c < "$d/p"))); if [ "$s" -gt LIMIT ]; then '
    'echo "the change is too large: $s bytes, the limit is LIMIT" >&2; exit 3; fi; '
    'h=$(git hash-object --no-filters "$d/p"); cat "$d/p"; echo; echo "TC_PATCH $t $h"'
)
END = re.compile(rb"\nTC_PATCH ([0-9a-f]{40,64}) ([0-9a-f]{40,64})\n\Z")
TREE = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")


def script(state: dict[str, Any]) -> str:
    """`READ_SCRIPT` against the tree that was checked out: `HEAD` moves when the coder commits."""
    base = state.get("checkout_tree") or ""
    return READ_SCRIPT.replace("BASE", base if TREE.fullmatch(base) else "HEAD").replace("LIMIT", str(PATCH_LIMIT))


def blob_id(data: bytes, like: str) -> str:
    """git's hash of `data`, of the same kind as `like`."""
    return hashlib.new("sha256" if len(like) == 64 else "sha1", b"blob %d\0" % len(data) + data).hexdigest()


def verified(answer: bytes) -> tuple[bytes, str]:
    """The patch and its tree id; `NodeError` unless the whole patch came."""
    end = END.search(answer)
    if end and blob_id(answer[:end.start()], end[2].decode()) == end[2].decode():
        return answer[:end.start()], end[1].decode()
    raise NodeError(f"the patch that came is incomplete ({len(answer)} bytes)")


def read(node: Node, state: dict[str, Any], timeout: float) -> tuple[bytes, str]:
    """The coder's change and the id of the tree with it. `b""`: there are no changes. Any failure is raised."""
    try:
        return verified(node.shell(script(state), timeout=timeout, limit=PATCH_LIMIT + END_MAX))
    except TooLarge:                            # the container's own check did not hold
        raise NodeError(f"the change is too large: the limit is {PATCH_LIMIT} bytes") from None


def reason(exc: BaseException) -> str:
    """One line; a timeout's own text starts with the whole command."""
    if isinstance(exc, subprocess.TimeoutExpired):
        return f"no answer within {exc.timeout:g} s"
    return f"{type(exc).__name__}: {' '.join(str(exc).split())}"[:300]


class Copier:
    """Copies the change out of the container while the run lives, until its automatic end or a stop begins."""

    def __init__(self, agent: "Agent") -> None:
        self.agent = agent

    def loop(self) -> None:
        agent, rest = self.agent, COPY_EVERY_S
        while not agent.stop.wait(rest) and not agent.ending and not agent.completion.claimed:
            rest, begun = COPY_EVERY_S, time.monotonic()
            if not started(agent.state):
                continue
            try:
                self.copy()
            except RunEnding:
                return
            except Exception as exc:  # noqa: BLE001 - the last good copy stays, and the next try comes
                agent.state["copy_error"] = reason(exc)
                agent.log(f"the change was not copied: {agent.state['copy_error']}")
            rest = max(rest, COPY_REST * (time.monotonic() - begun))

    def copy(self) -> None:
        agent, at = self.agent, now_iso()       # the time before the read: a later change may not be in it
        patch, tree = read(agent.node, agent.state, COPY_LIMIT_S)
        write_atomic(agent.rd.recovered, patch)
        # No lock before this: a slow step may hold it, and a stop must find the file and its record alike.
        agent.state["copy"] = {"at": at, "bytes": len(patch), "tree": tree, "blob": blob_id(patch, tree)}
        agent.state["copy_error"] = None
        agent.save()


def started(state: dict[str, Any]) -> bool:
    """Whether a task may have changed the work tree."""
    return any(not t.get("refused") for t in state.get("tasks") or [])


def tasks_run(state: dict[str, Any]) -> int:
    return sum(not t.get("refused") for t in state.get("tasks") or [])


def patch_record(state: dict[str, Any], tree: str | None, size: int) -> dict[str, Any]:
    """What `run.json` says of `patch.diff`. `tasks`: how many it covers, so that a later task makes it stale."""
    return {"tree": tree, "bytes": size, "tasks": tasks_run(state)}


def saved(state: dict[str, Any]) -> bool:
    """Whether the whole change at the end of the work is in `patch.diff`.

    #14626: also when the agent was killed after it saved the patch, before it could record a stop or a test.
    """
    patch = state.get("patch") or {}
    return bool((state.get("stop") or {}).get("patch_saved") or
                patch.get("bytes") is not None and (state.get("finalized_at") or patch.get("tasks") == tasks_run(state)))


def unsaved(state: dict[str, Any], rd: RunDir) -> bool:
    """Whether a task ran and its change is not saved. The local node keeps its work directory in the run directory, where
    `finalize` still reads it, so nothing is lost there."""
    kept = state.get("node") == "local" and (rd.path / "node-work" / ".git").exists()
    return started(state) and not saved(state) and not kept


def recovered(state: dict[str, Any], rd: RunDir) -> tuple[dict[str, Any] | None, str]:
    """The last copy, checked against its record, and a remark; `None` when there is none to rely on."""
    copy, failed = state.get("copy"), state.get("copy_error")
    remark = f"; the last copy failed: {failed}" if failed else ""
    if not copy:
        return None, "no copy was made" + remark
    try:
        data = rd.recovered.read_bytes()
    except OSError as exc:
        return None, f"{rd.recovered} cannot be read: {exc}"
    if blob_id(data, copy["blob"]) != copy["blob"]:
        return None, f"{rd.recovered} does not match the record of the copy of {copy['at']}"
    end = parse_iso((state.get("stop") or {}).get("at") or now_iso())
    age = max(0, round((end - parse_iso(copy["at"])).total_seconds()))
    return {"path": str(rd.recovered), "bytes": copy["bytes"], "tree": copy["tree"], "at": copy["at"], "age_s": age}, remark


def settle(state: dict[str, Any], rd: RunDir, why: str | None = None) -> None:
    """At a run's end, after its other records: a change that is not saved makes the run and its teardown failed.

    `cleanup` stays what the listing proved about the containers.
    """
    if not unsaved(state, rd):
        state.pop("work", None)
        return
    if not state.get("work"):                   # a later verb changes nothing: the container is gone
        found, remark = recovered(state, rd)
        state["work"] = {"result": "failed", "why": (why or "nobody saved it before the run's end")[:400],
                         "recovered": found, "remark": remark}
    state["node_status"] = "failed"
    state["node_error"] = state.get("node_error") or f"the change was not saved: {state['work']['why']}"
    left = (state.get("teardown") or {}).get("leftover")
    state["teardown"] = {"result": "failed", "leftover": left or None, "at": now_iso()}


def text(state: dict[str, Any]) -> str | None:
    """What the verbs print about lost work; `None` when there is none."""
    if not (work := state.get("work")):
        return None
    found, why = work["recovered"], f"FAILED: the change at the end of the run was not saved ({work['why']})"
    if not found:
        return f"{why}; nothing was recovered ({work['remark']})"
    size = f"{found['bytes']} bytes" if found["bytes"] else "it had no changes"
    return (f"{why}; recovered: {found['path']} ({size}), copied at {found['at']}, {found['age_s']} s before the stop; "
            f"later changes are lost{work['remark']}")
