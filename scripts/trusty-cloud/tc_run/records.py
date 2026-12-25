"""Whether a run's records are complete, for every verb that reports them (#14192).

Why: when the agent dies before it can save the run's end (a disk that stays full, a kill), `run.json` still says a
task is running and nothing says events may be missing; partial sums would then read as complete.
What: the agent holds an exclusive `flock` on the run directory for its whole life (`hold`); the kernel frees it
however the agent ends, and it needs no disk space. `load` reads `run.json` for a verb; when the agent is gone and a
task is still `running`, it marks that task `failed` and sets `events_lost`, so the figures become unknown, and it
rewrites `run.json` and both metrics files. `note` names an incomplete run on stderr.
Test: `tests.test_dead_agent`.
"""
# #14192: incomplete records.

from __future__ import annotations

import fcntl
import os
import sys
from typing import Any

from . import metrics, ops
from .rundir import RunDir, pid_alive

UNRECORDED = "the agent ended without recording the run's end; events may be missing"


def hold(rd: RunDir, wait: bool = True) -> int | None:
    """Lock the run directory; the descriptor to close, or `None` when another process holds it (`wait` false)."""
    fd = os.open(rd.path, os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | (0 if wait else fcntl.LOCK_NB))
    except BlockingIOError:
        os.close(fd)
        return None
    except BaseException:
        os.close(fd)
        raise
    return fd


def hold_if_agent_gone(rd: RunDir, state: dict[str, Any]) -> int | None:
    """The run directory's lock when the agent is proven gone, else `None`.

    A dead pid is proof. A live pid may be another process by now, so a free lock is proof too, but only for an agent
    that takes the lock (`agent_lock`).
    """
    if not pid_alive(state.get("agent_pid")):
        return hold(rd)
    return hold(rd, wait=False) if state.get("agent_lock") else None


def agent_gone(rd: RunDir, state: dict[str, Any]) -> bool:
    """Whether the agent is proven gone."""
    fd = hold_if_agent_gone(rd, state)
    if fd is None:
        return False
    os.close(fd)
    return True


def _running(state: dict[str, Any]) -> list[dict[str, Any]]:
    return [t for t in state.get("tasks") or [] if t.get("status") == "running"]


def load(rd: RunDir) -> tuple[dict[str, Any], bool]:
    """`run.json`, marked incomplete if its agent died on a running task; False when the mark could not be saved."""
    state = rd.load()
    if not _running(state):
        return state, True
    fd = hold_if_agent_gone(rd, state)
    if fd is None:
        return state, True
    try:                                        # the lock also keeps two verbs from marking at once
        state = rd.load()                       # the agent may have recorded the end after the first read
        if not _running(state):
            return state, True
        for task in _running(state):
            task["status"] = "failed"           # `ended` stays unknown: nobody saw it
        state["events_lost"] = state.get("events_lost") or UNRECORDED
        state["node_status"], state["node_error"] = "failed", state.get("node_error") or UNRECORDED
        return state, _save(rd, state)
    finally:
        os.close(fd)


def _save(rd: RunDir, state: dict[str, Any]) -> bool:
    saved = True
    try:
        rd.save(state)
    except OSError as exc:
        saved = _warn(f"the mark could not be saved in run.json: {exc}")
    try:
        metrics.write(rd, state, rd.read_events(), ops.load_transcript(rd))
    except Exception as exc:  # noqa: BLE001 - an odd event must not hide the mark; the old figures must go
        saved = _warn(f"metrics.json could not be written: {exc}")
        try:
            set_metrics_aside(rd)
        except OSError as err:
            _warn(f"the old metrics.json may show partial figures: {err}")
    return saved


def _warn(text: str) -> bool:
    print(f"tc-run: {text}", file=sys.stderr, flush=True)
    return False


def set_metrics_aside(rd: RunDir) -> None:
    """Old figures can say `done` or be partial; a rename keeps them and needs no disk space."""
    for path in (rd.metrics, rd.path / "measurements.json"):
        if path.exists():
            os.replace(path, path.with_name(f"{path.stem}.stale.json"))


def why_incomplete(state: dict[str, Any]) -> str | None:
    """Why the run's records are incomplete, on one line; `None` when they are not."""
    return " ".join(str(state["events_lost"]).split()) if state.get("events_lost") else None


def note(state: dict[str, Any]) -> None:
    """Name an incomplete run on stderr, next to whatever the verb prints."""
    why = why_incomplete(state)
    if why:
        _warn(f"records incomplete: {why}; calls, latency, tokens and cost are unknown")
