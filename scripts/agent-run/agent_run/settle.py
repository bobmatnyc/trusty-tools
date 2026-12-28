"""The end of a run: fetch the work, then delete, then look, then write `result.json` (#14589).

Why: the keeper does this, and a later `stop` or `result` does it again when the keeper died or the node was away.
What: nothing is deleted before the work is here with the right hash. `cleanup.result` is `clean` only after a look
that saw nothing; a look that fails is `not proven`. Work that is gone is `lost`; work that may still be on the node is
`not collected`, and the next `result` tries again.
Test: `tests.test_flow`, `tests.test_settle`.
"""

from __future__ import annotations

import hashlib
import json
import time
from typing import TypedDict

from .agents import UNKNOWN, Figure, figures
from .backend import Backend, BackendError, Fetched
from .rundir import RunDir

LOOK_S = 15.0
SETTLE_S = 60.0             # to fetch the work, on top of the node's silence limit
STATUS = {"timeout": "timeout", "cancelled": "cancelled", "unreachable": "unreachable", "setup_error": "setup_error"}


class Cleanup(TypedDict):
    result: str             # clean, left, not proven
    left: list[str]
    detail: str


class Result(TypedDict):
    run_id: str
    status: str
    detail: str
    exit_code: Figure
    work: str               # saved, lost, none, not collected
    patch: str
    log: str
    wall_s: dict[str, Figure]
    tokens: dict[str, Figure]
    cost_usd: Figure
    cleanup: Cleanup


def blank(rd: RunDir, status: str, detail: str, work: str) -> Result:
    none = figures(b"")
    setup = rd.state()["setup_s"]
    return {"run_id": rd.run_id, "status": status, "detail": detail, "exit_code": UNKNOWN, "work": work,
            "patch": UNKNOWN, "log": UNKNOWN,
            "wall_s": {"setup": UNKNOWN if setup is None else setup, "agent": UNKNOWN},
            "tokens": none.tokens, "cost_usd": none.cost_usd,
            "cleanup": {"result": "not proven", "left": [], "detail": "no look yet"}}


def wait_fetch(backend: Backend, rd: RunDir, window_s: float) -> Fetched:
    """Ask until the node has an end to report; the last error counts when the window closes."""
    limit = time.monotonic() + window_s
    while True:
        error = BackendError("the run has not ended on the node")
        try:
            got = backend.fetch(rd.run_id)
            if got.state == "absent" or got.state == "done" and whole(got):
                return got
        except BackendError as exc:
            error = exc
        if time.monotonic() >= limit:
            raise error
        time.sleep(1.0)


def whole(got: Fetched) -> bool:
    """The saved work arrived as the node wrote it; else the fetch is repeated."""
    if "node.json" not in got.files or "agent.log" not in got.files:
        raise BackendError("the saved work did not arrive complete")
    want = json.loads(got.files["node.json"])["patch_sha256"]
    if want is not None and hashlib.sha256(got.files.get("patch.diff", b"")).hexdigest() != want:
        raise BackendError("the patch did not arrive as it was saved")
    return True


def collected(rd: RunDir, got: Fetched) -> Result:
    """The result of work that is here, before the cleanup."""
    node = json.loads(got.files["node.json"])
    seen = figures(got.files["agent.log"])
    reason, code, saved = node["reason"], node["exit_code"], node["patch_sha256"] is not None
    ok = reason == "exited" and code == 0 and not seen.is_error
    status = STATUS.get(reason, "ok" if ok else "agent_error")
    if not saved and reason != "setup_error":
        status = "lost"
    if not node["killed"]:
        status = "kill_failed"
    detail = node["detail"] or ("" if reason in ("exited", status) else reason)
    out = blank(rd, status, detail, "saved" if saved else "none" if reason == "setup_error" else "lost")
    out["log"] = str(rd.write("agent.log", got.files["agent.log"]))
    if saved:
        out["patch"] = str(rd.write("patch.diff", got.files["patch.diff"]))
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


def settle(backend: Backend, rd: RunDir, window_s: float) -> Result:
    """Bring the run to its last known state and write it. The caller holds the run's lock."""
    old = read_result(rd)
    if old and old["work"] != "not collected":
        if old["cleanup"]["result"] != "clean":
            old["cleanup"] = clean_up(backend, rd.run_id)
            rd.write_json("result.json", old)
        return old
    state = rd.state()
    try:
        got = wait_fetch(backend, rd, window_s)
    except BackendError as exc:
        result = blank(rd, "unreachable", f"{state['error']} {exc}".strip(), "not collected")
        rd.write_json("result.json", result)
        return result
    if not state["launched"]:
        result = blank(rd, "setup_error", state["error"] or "the keeper ended during the setup", "none")
    elif got.state == "absent":
        result = blank(rd, "lost", "the run folder is gone from the node", "lost")
    else:
        result = collected(rd, got)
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
