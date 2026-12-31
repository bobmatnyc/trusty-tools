"""Checkout, finalize and teardown: the steps that touch the node (#14140).

Why: the agent runs them while it holds the node pipe; a CLI verb runs the
same code when the agent is gone, so both paths stay one implementation.
What: `prepare_source` resolves the repo on the Mac (a local path, or a bare
clone of a URL into the run dir) and the pinned SHA; `checkout` streams a
`git archive` tar of that SHA into the coding container's `/work` (`docker
exec -i ... tar -x`, as the container user, so `tc` owns the files) and
makes a base commit there. `finalize` exports `patch.diff`, records the
patched tree id, and runs the test in a SEPARATE step (on the remote node
always a `--test-image` container; a run without that image is refused),
never in the coding container, which has no toolchain. `teardown` removes the
container and lists what still carries the run label. `save_mock_requests`
copies a mock run's `TCODE_MOCK_RECORD` file to `mock-requests.jsonl`
wherever the patch is saved (finalize, and `stops.save_patch`).
Test: `tests.test_flow.FlowTest.test_full_rehearsal_flow`,
`tests.test_flow.FlowTest.test_finalize_twice_is_byte_identical`.
"""
# #14140: node steps shared by the agent and the CLI.

from __future__ import annotations

import io
import os
import re
import shlex
import signal
import subprocess
import sys
import tarfile
import time
from typing import Any, Callable

from . import metrics, recovery, template
from .gate import GRACE_S, Gate
from .nodes import CHECKOUT_SCRIPT, LIMIT_EXIT, LINK_MODELS, Node, NodeError, TooLate, not_this_runs_tunnel
from .rpc import RpcError, RpcPipe
from .rundir import RunDir, dump_json, now_iso, pid_alive, remaining_s, write_atomic  # noqa: F401 - re-export
from .signers import processes, signer_state


def _git(gate: Gate, *args: str, timeout: float = 600) -> bytes:
    proc = gate.run(["git", *args], b"", timeout)
    if proc.returncode != 0:
        raise NodeError(f"git {args[0]} failed: {proc.stderr.decode(errors='replace').strip()[-300:]}")
    return proc.stdout


def prepare_source(state: dict[str, Any], run_dir: RunDir, gate: Gate | None = None) -> str:
    """The local git dir to archive from; sets `state['sha']` to the full SHA."""
    gate = gate or Gate()
    repo = state["repo"]
    if os.path.isdir(repo):
        src = repo
    else:
        src = str(run_dir.path / "src.git")
        if not os.path.isdir(src):
            _git(gate, "clone", "--bare", "--quiet", repo, src, timeout=1800)
    state["source_dir"] = src
    state["sha"] = _git(gate, "-C", src, "rev-parse", "--verify", f"{state['sha']}^{{commit}}").decode().strip()
    state["base_tree"] = _git(gate, "-C", src, "rev-parse", f"{state['sha']}^{{tree}}").decode().strip()
    return src


def base_diff(src: str, sha: str, gate: Gate) -> bytes:
    """A binary diff from the empty tree to `sha`, immune to the user's diff config."""
    empty = _git(gate, "-C", src, "hash-object", "-t", "tree", "--stdin").decode().strip()
    return _git(gate, "-C", src, "-c", "diff.noprefix=false", "-c", "diff.mnemonicPrefix=false",
                "-c", "core.quotePath=true", "diff", "--binary", "--no-color", "--no-ext-diff",
                "--no-textconv", "--no-renames", "--src-prefix=a/", "--dst-prefix=b/", empty, sha)


def checkout(state: dict[str, Any], run_dir: RunDir, node: Node) -> None:
    """Put the pinned SHA's files in the coding container's work dir, and a template's instructions in its home (#14197)."""
    src = state.get("source_dir") or prepare_source(state, run_dir, node.gate)
    out = node.shell(CHECKOUT_SCRIPT, stdin=base_diff(src, state["sha"], node.gate)).decode().strip().splitlines()
    state["checkout_tree"] = out[-1].strip() if out else None
    state["times"]["checkout_done"] = now_iso()
    template.deliver(state, run_dir, node)


def _test_input(state: dict[str, Any], patch: bytes, gate: Gate) -> bytes:
    """A tar of `src/` (the pinned SHA) plus `patch.diff`."""
    raw = _git(gate, "-C", state["source_dir"], "archive", "--format=tar", "--prefix=src/", state["sha"])
    buf = io.BytesIO(raw)
    with tarfile.open(fileobj=buf, mode="a") as tar:
        info = tarfile.TarInfo("patch.diff")
        info.size = len(patch)
        info.mode = 0o644
        tar.addfile(info, io.BytesIO(patch))
    return buf.getvalue()


def _marker(log: str, name: str) -> str | None:
    value = None
    for line in log.splitlines():
        if line.startswith(f"{name}="):
            value = line.split("=", 1)[1].strip()
    return value or None


def run_test_step(state: dict[str, Any], run_dir: RunDir, node: Node, patch: bytes, no_agent: bool = False) -> str | None:
    """Rebuild pinned SHA + patch away from the coding container and run --test.

    `no_agent`: a killed agent's test container can still have the name, and docker refuses a second one (#14626).

    #14479: only a step that came to its own end has a result, whatever the test printed; `error` says why there is none.
    A step that is too late to start leaves test.log and the record as they were, and its reason is returned.
    Test: `tests.test_test_limit`.
    """
    started = now_iso()
    where = f"container {state['test_image']}" if state.get("test_image") else f"{node.kind} scratch checkout"
    if not state.get("source_dir"):
        prepare_source(state, run_dir, node.gate)
    error = None
    try:
        if no_agent:
            node.remove_test()
        proc = node.run_test(_test_input(state, patch, node.gate), state["test"], timeout=state.get("test_timeout_s", 1800))
        log = proc.stdout.decode(errors="replace") + proc.stderr.decode(errors="replace")
        if proc.returncode == LIMIT_EXIT:
            error = "the test was ended at the run's deadline, by its container's own limit"
        elif proc.returncode != 0:
            last = (proc.stderr.decode(errors="replace").strip().splitlines() or ["no error text"])[-1]
            error = f"the test step failed: exit {proc.returncode}: {last[:300]}"
        if error:
            log += f"\ntc-run: {error}\n"
    except TooLate as exc:
        return str(exc)
    except (subprocess.TimeoutExpired, NodeError, OSError) as exc:
        error = recovery.reason(exc) if isinstance(exc, subprocess.TimeoutExpired) else str(exc)[:300]
        log = f"tc-run: test step failed to run: {error}\n"
    run_dir.test_log.write_text(log)
    code = None if error else _marker(log, "TC_TEST_EXIT")
    if not error and not (code and code.lstrip("-").isdigit()):
        error = "its output has no exit code; see test.log"
    state["test_run"] = {
        "command": state["test"], "where": where, "started": started, "ended": now_iso(),
        "exit_code": int(code) if code and code.lstrip("-").isdigit() else None,
        "base_tree": _marker(log, "TC_BASE_TREE"), "tested_tree": _marker(log, "TC_TESTED_TREE"),
        "error": error,
    }
    return None


def save_mock_requests(state: dict[str, Any], run_dir: RunDir, node: Node, timeout: float = 60) -> None:
    """#14140: copy a mock run's `TCODE_MOCK_RECORD` file to `mock-requests.jsonl`; never fails the caller."""
    if state.get("model") != "mock":
        return
    try:
        data = node.shell(f"cat -- {shlex.quote(node.mock_record_path)} 2>/dev/null || true", timeout=timeout)
    except (NodeError, subprocess.TimeoutExpired, OSError) as exc:
        print(f"tc-run: mock requests not saved: {exc}", flush=True)
        return
    if data:
        write_atomic(run_dir.mock_requests, data)


def fetch_transcript(pipe: RpcPipe | None, state: dict[str, Any], run_dir: RunDir) -> dict[str, Any] | None:
    """`session.get_transcript`, saved to `transcript.json`; the saved copy when the pipe is gone.

    #14139: the saved copy records how many tasks it covers, so a later task makes it stale.
    Test: `tests.test_metrics.MetricsTest.test_a_transcript_saved_before_a_stopped_follow_up_task_is_unknown`.
    """
    if pipe is not None and state.get("session_id") and not pipe.closed:
        try:
            record = pipe.call("session.get_transcript", {"session_id": state["session_id"]})
            # #14139: the tasks this copy covers; a later task makes it stale (metrics._open).
            record[metrics.TASKS_COVERED] = sum(t.get("status") != "running" for t in state.get("tasks") or [])
            write_atomic(run_dir.transcript, dump_json(record))
            return record
        except RpcError as exc:
            print(f"tc-run: transcript unavailable: {exc}", flush=True)
    return load_transcript(run_dir)


def load_transcript(run_dir: RunDir) -> dict[str, Any] | None:
    import json

    return json.loads(run_dir.transcript.read_text()) if run_dir.transcript.exists() else None


def finalize(state: dict[str, Any], run_dir: RunDir, node: Node, pipe: RpcPipe | None, patch_kept: bool = False) -> str:
    """Export the patch, test it in a separate step, write metrics.json.

    Idempotent: a run already finalized (and not continued since) writes
    nothing, so a second call leaves every file byte-identical. A run whose node
    cannot run its test is refused before anything is read or recorded.
    #14479: a patch that cannot be read leaves the run not finalized, so a later call tries again.
    #14187: a saved patch whose test step gave no exit code is tested again. `patch_kept`: `patch.diff` is this run's.
    """
    if state.get("finalized_at") and run_dir.metrics.exists() and not untested(state):
        return "already finalized; nothing written"
    if any(t.get("status") == "running" for t in state.get("tasks") or []):
        raise NodeError("a task is still running; `tc-run stop` it first")
    node.check_test()
    patch: bytes | None
    kept = (state.get("stop") or {}).get("patch_saved") or pipe is None and recovery.saved(state)
    if patch_kept or kept and run_dir.patch.exists():
        # #14140: the stop kept the patch before it removed the coding container; #14626: or an agent that was killed then.
        patch = run_dir.patch.read_bytes()
        state["patch"] = recovery.patch_record(state, (state.get("patch") or {}).get("tree"), len(patch))
    else:
        try:
            patch, tree = recovery.read(node, state, 600)
            write_atomic(run_dir.patch, patch)
            state["patch"] = recovery.patch_record(state, tree, len(patch))
            run_dir.save(state)                         # #14626: before the test step, which can be slow
            save_mock_requests(state, run_dir, node)
        except (NodeError, subprocess.TimeoutExpired, OSError) as exc:
            patch = state["test_run"] = None        # an earlier result is of another patch
            state["patch"] = {"tree": None, "bytes": None, "error": recovery.reason(exc)}
    if not state.get("finalized_at"):
        state["test_run"] = None                    # #14479: from before a later task, so of another patch
    refused = run_test_step(state, run_dir, node, patch, pipe is None and not patch_kept) if patch is not None else None
    transcript = fetch_transcript(pipe, state, run_dir)
    if patch is None:
        state["finalized_at"] = None
    else:
        state["times"]["ended"] = state["times"].get("ended") or now_iso()
        state["finalized_at"] = now_iso()
    if state.get("work"):
        recovery.settle(state, run_dir)
    metrics.write(run_dir, state, run_dir.read_events(), transcript)
    exit_code = (state.get("test_run") or {}).get("exit_code")
    why = refused or (state.get("test_run") or {}).get("error")
    return (f"patch {len(patch) if patch is not None else 'unknown'} bytes; test exit {metrics.fig(exit_code)}"
            + (f": {why}" if why else ""))


def untested(state: dict[str, Any]) -> bool:
    """A patch is saved, but its test step gave no exit code."""
    return (state.get("patch") or {}).get("bytes") is not None and (state.get("test_run") or {}).get("exit_code") is None


def teardown(state: dict[str, Any], run_dir: RunDir, node: Node) -> str:
    """Remove the container, then check for anything left with the run label."""
    previous = state.get("teardown") or {}
    result, _, left, detail = end_without_agent(state, node, "teardown", node.remove, node.leftovers)
    if result == "unproven":
        result, state["teardown_error"] = "failed", detail
    if previous.get("result") == "clean" and result == "clean" and run_dir.metrics.exists():
        return "clean (already torn down; nothing written)"
    state["teardown"] = {"result": result, "leftover": left, "at": now_iso()}
    state["node_status"] = "decommissioned" if result == "clean" else "failed"
    state["compute_usd"] = node.compute_usd()
    recovery.settle(state, run_dir)
    metrics.write(run_dir, state, run_dir.read_events(), load_transcript(run_dir))
    if state.get("work"):
        return f"failed cleanup:{state['cleanup']['result']}" + (f": {detail}" if detail else "")
    return f"{result}: {detail}" if detail else result


def end_without_agent(state: dict[str, Any], node: Node, by: str, remove: Callable[[], Any],
                      listing: Callable[[], list[str]]) -> tuple[str, Any, list[str] | None, str | None]:
    """#14192: the one stop of a run whose agent is gone (`stop`, `teardown`, `cleanup`), in the agent's own order:
    cut the link, remove, list what is left, record. A stop already on record stays. Returns `removal`'s answer.
    Test: `tests.test_stop_paths.KillTest.test_after_a_kill_the_next_verb_ends_the_tunnel_and_removes_the_rest`.
    """
    lost = end_tunnel(state)                    # why the tunnel may still live
    result, removed, left, detail = removal(lambda: (remove(), node.clear_link())[0], listing)
    if lost:                                    # `[]` left would say clean
        result, left, detail = "leftovers" if left else "unproven", left or None, "; ".join(filter(None, (detail, lost)))
    record_cleanup(state, result, by, detail)
    at = now_iso()
    state["times"]["ended"] = state["times"].get("ended") or at
    if not state.get("stop"):
        state["stop"] = {"by": "operator", "reason": f"tc-run {by.removeprefix('tc-run ')} (no agent)", "at": at,
                         "cancel": None, "patch_saved": recovery.saved(state), "cleanup": result}
    return result, removed, left, detail


def end_tunnel(state: dict[str, Any]) -> str | None:
    """Why: with the agent gone, its recorded `tunnel_pid` may now be another process (#14140).
    What: SIGTERM the pid only when `ps` shows an ssh whose command forwards this run's
    `<evo_dir>/signer.sock`; otherwise leave it running and say why on stderr. A pid that exits before the
    signal has already ended, so the caller's stop or teardown goes on. #14192: waits for its end; SIGKILL after
    `GRACE_S`. Returns `None` only when the end is proven, else why the tunnel may still live.
    Test: `tests.test_live_fixes.UnreachableEvoTests.test_no_agent_stop_leaves_a_foreign_process_on_the_recorded_tunnel_pid_running`,
    `tests.test_live_fixes.UnreachableEvoTests.test_no_agent_stop_ends_this_runs_own_tunnel`,
    `tests.test_stop_paths.TunnelProofTest`,
    `tests.test_live_fixes.UnreachableEvoTests.test_no_agent_stop_records_the_stop_when_the_tunnel_pid_exits_before_the_signal`,
    `tests.test_live_fixes.UnreachableEvoTests.test_teardown_removes_the_node_when_the_tunnel_pid_exits_before_the_signal`.
    """
    try:
        return _end_tunnel(state)
    except ProcessLookupError:
        return None                             # #14140: it exited after the `ps` check
    except (NodeError, OSError, subprocess.TimeoutExpired) as exc:
        tunnel = state.get("tunnel_pid")
        return None if tunnel and not pid_alive(tunnel) else f"the tunnel (pid {tunnel or 'unknown'}) may still live: {exc}"


def _end_tunnel(state: dict[str, Any]) -> None:
    if not state.get("tunnel_pid") and state.get("model") in LINK_MODELS:       # #14192: died before the save of it
        own = re.compile(rf"(?:\S*/)?ssh .* (/\S*/tc-runs/{re.escape(state['run_id'])})/signer\.sock:")
        for pid, found in ((p, own.match(command)) for p, command in processes().items()):
            if found:
                state.update(tunnel_pid=pid, evo_dir=found[1])
    tunnel = state.get("tunnel_pid")
    if not pid_alive(tunnel):
        return
    why = not_this_runs_tunnel(tunnel, state.get("evo_dir"))
    if why:
        print(f"tc-run: tunnel pid {tunnel} left running: {why}", file=sys.stderr, flush=True)
        return
    for sig in (signal.SIGTERM, signal.SIGKILL):
        os.kill(tunnel, sig)
        limit = time.monotonic() + GRACE_S
        while time.monotonic() < limit:
            if not pid_alive(tunnel) or not_this_runs_tunnel(tunnel, state.get("evo_dir")):
                return
            time.sleep(0.05)
    raise NodeError("it is still running after SIGKILL")


def record_cleanup(state: dict[str, Any], result: str, by: str, detail: str | None = None) -> None:
    """#14140: whether the run's containers are proven gone: clean, leftovers, or unproven (the node did not answer)."""
    state["cleanup"] = {"result": result, "by": by, "detail": detail, "at": now_iso()}
    state["signer"] = signer_state(state)


def prove_removed(node: Node, log: Any) -> tuple[str, list[str] | None, str | None]:
    """Remove the run's containers and its folder, then list what is left.

    Returns (result, leftover, detail): `clean` / `leftovers` when the label check answered, `unproven` with the
    error when a node command failed or timed out (an unreachable node), so the caller still records the stop.
    """
    result, _, left, detail = removal(lambda: (node.remove(), node.clear_link()), node.leftovers)
    if result == "unproven":
        log(f"cleanup unproven: {detail}")
    return result, left, detail


def removal(remove: Callable[[], Any], listing: Callable[[], list[str]]) -> tuple[str, Any, list[str] | None, str | None]:
    """Remove, then list: (clean | leftovers | unproven, what `remove` returned, left, detail)."""
    try:
        removed = remove()
        left = listing()
    except (NodeError, subprocess.TimeoutExpired, OSError) as exc:
        return "unproven", None, None, f"{type(exc).__name__}: {exc}"[:400]
    return ("clean" if not left else "leftovers"), removed, left, ", ".join(left) or None


def cleanup(state: dict[str, Any] | None, run_dir: RunDir | None, node: Node,
            run_id: str | None) -> tuple[str, list[str], list[str] | None, str | None]:
    """`tc-run cleanup`: remove every container and volume with the run label (`run_id` None: any run's).

    With a run dir, records the result in `state` and rewrites metrics.json; returns (result, removed, left,
    detail).
    """
    remove, listing = lambda: node.remove_labelled(run_id), lambda: node.labelled(run_id)
    if state is None or run_dir is None:
        result, removed, left, detail = removal(remove, listing)
        return result, removed or [], left, detail
    result, removed, left, detail = end_without_agent(state, node, "tc-run cleanup", remove, listing)
    if result != "unproven":
        state["teardown"] = {"result": result, "leftover": left, "at": now_iso()}
        state["node_status"] = "decommissioned" if result == "clean" else "failed"
    recovery.settle(state, run_dir)
    metrics.write(run_dir, state, run_dir.read_events(), load_transcript(run_dir))
    return result, removed or [], left, detail
