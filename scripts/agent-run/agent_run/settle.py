"""The end of a run: fetch the work, then delete, then look, then write `result.json` (#14589).

Why: the keeper does this, and a later `stop` or `result` does it again when the keeper died or the node was away.
What: nothing is deleted before the work is here with the right hash, and it is stored before any figure is read. `cleanup.result` is `clean` only after a look
that saw nothing; a look that fails is `not proven`. Work that is gone is `lost`; work that may still be on the node is
`not collected`, and the next `result` tries again.
Test: `tests.test_flow`, `tests.test_settle`.
"""

from __future__ import annotations

import datetime
import hashlib
import json
import os
import tempfile
import time
from pathlib import Path
from typing import Any, TypedDict

from .agents import UNKNOWN, Figure, figures
from .backend import Backend, BackendError, Fetched
from .rundir import RunDir

LOOK_S = 15.0
RECORD = 1024 * 1024
OVERHEAD = 80 * 1024 * 1024  # the log (64 MiB at most) and the tar around the files
CUT_S = 20.0                # a cut link is noticed this late
SETTLE_S = 60.0             # to fetch the work, on top of the node's silence limit
STATUS = {"timeout": "timeout", "cancelled": "cancelled", "unreachable": "unreachable", "setup_error": "setup_error",
          "size_limit": "size_limit", "log_limit": "size_limit"}


class Cleanup(TypedDict):
    result: str             # clean, left, not proven
    left: list[str]
    detail: str


class Result(TypedDict):
    run_id: str
    status: str
    detail: str
    exit_code: Figure
    work: str               # saved, saved_except_ignored, partial, lost, none, not collected
    missing: list[str]      # files that are not in the patch, with the reason; at most 50
    missing_count: int
    ignored: list[str]      # files left out because the repository ignores them; at most 50
    ignored_count: int
    kept_until: str         # when the node deletes work that is not collected
    patch: str
    log: str
    wall_s: dict[str, Figure]
    tokens: dict[str, Figure]
    cost_usd: Figure
    cleanup: Cleanup


def blank(rd: RunDir, status: str, detail: str, work: str) -> Result:
    none = figures(None)
    setup = rd.state()["setup_s"]
    return {"run_id": rd.run_id, "status": status, "detail": detail, "exit_code": UNKNOWN, "work": work,
            "missing": [], "missing_count": 0, "ignored": [], "ignored_count": 0, "kept_until": "",
            "patch": UNKNOWN, "log": UNKNOWN,
            "wall_s": {"setup": UNKNOWN if setup is None else setup, "agent": UNKNOWN},
            "tokens": none.tokens, "cost_usd": none.cost_usd,
            "cleanup": {"result": "not proven", "left": [], "detail": "no look yet"}}


def wait_fetch(backend: Backend, rd: RunDir, window_s: float, into: Path) -> Fetched:
    """Ask until the node has an end to report; the last error counts when the window closes."""
    limit = time.monotonic() + window_s
    while True:
        error = BackendError("the run has not ended on the node")
        try:
            got = backend.fetch(rd.run_id, into, rd.run()["patch_limit"] + OVERHEAD)
            if got.state == "absent" or got.state == "done" and whole(got):
                return got
        except BackendError as exc:
            error = exc
        if time.monotonic() >= limit:
            raise error
        time.sleep(1.0)


def node_record(got: Fetched) -> dict[str, Any]:
    """node.json, written by our own program on the node."""
    try:
        with open(got.files["node.json"], "rb") as f:
            record: dict[str, Any] = json.loads(f.read(RECORD))
        return record
    except ValueError:
        raise BackendError("the node's record cannot be read") from None


def whole(got: Fetched) -> bool:
    """The saved work arrived as the node wrote it; else the fetch is repeated."""
    if "node.json" not in got.files or "agent.log" not in got.files:
        raise BackendError("the saved work did not arrive complete")
    want = node_record(got)["patch_sha256"]
    if want is not None:
        if "patch.diff" not in got.files:
            raise BackendError("the patch did not arrive")
        with open(got.files["patch.diff"], "rb") as f:
            if hashlib.file_digest(f, "sha256").hexdigest() != want:
                raise BackendError("the patch did not arrive as it was saved")
    return True


def collected(rd: RunDir, got: Fetched) -> Result:
    """The result of work that is here, before the cleanup."""
    node = node_record(got)
    os.replace(got.files["agent.log"], rd.path / "agent.log")
    if node["patch_sha256"] is not None:
        os.replace(got.files["patch.diff"], rd.path / "patch.diff")
    seen = figures(rd.path / "agent.log")
    reason, code, saved = node["reason"], node["exit_code"], node["patch_sha256"] is not None
    ok = reason == "exited" and code == 0 and not seen.is_error
    status = STATUS.get(reason, "ok" if ok else "agent_error")
    if not saved and reason != "setup_error":
        status = "lost"
    if not node["killed"]:
        status = "kill_failed"
    detail = node["detail"] or ("" if reason in ("exited", status) else reason)
    out = blank(rd, status, detail, "none" if reason == "setup_error" else "lost")
    out["log"] = str(rd.path / "agent.log")
    for name in ("missing", "missing_count", "ignored", "ignored_count"):
        out[name] = node[name]
    if saved:
        out["patch"] = str(rd.path / "patch.diff")
        out["work"] = "partial" if node["missing_count"] else "saved_except_ignored" if node["ignored_count"] else "saved"
    out["exit_code"] = UNKNOWN if code is None else code
    out["wall_s"]["agent"] = UNKNOWN if node["agent_s"] is None else node["agent_s"]
    out["tokens"], out["cost_usd"] = seen.tokens, seen.cost_usd
    return out


def clean_up(backend: Backend, run_id: str) -> Cleanup:
    """Delete, then look. Only the look decides."""
    limit = time.monotonic() + LOOK_S
    detail = ""
    try:
        backend.remove(run_id)
    except BackendError as exc:
        detail = str(exc)
    while True:
        try:
            left = backend.look(run_id)
        except BackendError as exc:
            return {"result": "not proven", "left": [], "detail": str(exc)}
        if not left:
            return {"result": "clean", "left": [], "detail": ""}
        if time.monotonic() >= limit:
            return {"result": "left", "left": left, "detail": detail}
        time.sleep(0.5)


def kept_until(rd: RunDir) -> float:
    """The earliest time at which the node deletes work that nobody fetched."""
    return rd.last_beat() - CUT_S + rd.run()["keep_s"]


def settle(backend: Backend, rd: RunDir, window_s: float) -> Result:
    """Bring the run to its last known state and write it. The caller holds the run's lock."""
    old = read_result(rd)
    if old and old["work"] != "not collected":
        if old["cleanup"]["result"] != "clean":
            old["cleanup"] = clean_up(backend, rd.run_id)
            rd.write_json("result.json", old)
        return old
    state = rd.state()
    with tempfile.TemporaryDirectory(dir=rd.path, prefix="fetch-") as into:
        try:
            got = wait_fetch(backend, rd, window_s, Path(into))
        except BackendError as exc:
            until = f"{datetime.datetime.fromtimestamp(kept_until(rd), datetime.timezone.utc):%Y-%m-%dT%H:%M:%SZ}"
            result = blank(rd, "unreachable", f"{state['error']} {exc}; the node deletes the work at about {until}",
                           "not collected")
            result["detail"], result["kept_until"] = result["detail"].strip(), until
            rd.write_json("result.json", result)
            return result
        if got.state == "done":
            result = collected(rd, got)         # a finished record counts, whatever the keeper had noted
            result["detail"] = f"{state['error']} {result['detail']}".strip()
        elif not state["launched"]:
            result = blank(rd, "setup_error", state["error"] or "the keeper ended during the setup", "none")
        else:
            result = blank(rd, "lost", "the run folder is gone from the node", "lost")
    rd.write_json("result.json", result)            # the work is here and named before anything is deleted
    result["cleanup"] = clean_up(backend, rd.run_id)
    rd.write_json("result.json", result)
    return result


def read_result(rd: RunDir) -> Result | None:
    try:
        result: Result = json.loads((rd.path / "result.json").read_bytes())
        return result
    except FileNotFoundError:
        return None
