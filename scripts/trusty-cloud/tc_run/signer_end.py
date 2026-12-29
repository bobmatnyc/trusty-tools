"""tc-run ends the signer of its own run, and proves that it is gone (#14626).

Why: a signer that lives on can sign paid calls until its own deadline, and nothing on the node can end it.
What: `end` is the last step of a run: the link is cut, the work saved and the node cleaned before it. It sends SIGTERM, on
which the signer waits for its calls in flight and logs its last lines, and SIGKILL only to one that stays. Right before
each signal `signers.check` reads the process again: only the pid that `start` recorded, with the start time it
recorded and a signer's command, gets one. `state["signer_end"]` says who ended it, when, and what proves it.
Test: `tests.test_signer_end`, `tests.test_signer_end_guard`.
"""
# #14626: the signer's end.

from __future__ import annotations

import os
import signal
import threading
import time
from typing import TYPE_CHECKING, Any

from . import signers
from .nodes import LINK_MODELS
from .rundir import now_iso

if TYPE_CHECKING:
    from .agent import Agent

TERM_WAIT_S = 10.0          # the signer itself waits up to 5 s for calls in flight (tc_signer.STOP_GRACE)
KILL_WAIT_S = 5.0
NOBODY = "not tc-run"


def ended(state: dict[str, Any]) -> bool:
    """Whether the signer's end is on record, or the run has no signer."""
    return state.get("model") not in LINK_MODELS or (state.get("signer_end") or {}).get("result") == "ended"


def end(state: dict[str, Any], by: str) -> None:
    """End the run's signer, and record it in `signer_end`; a proven end on record stays as it is."""
    if ended(state):
        return
    signals = list((state.get("signer_end") or {}).get("signals") or [])       # of an earlier try
    status, detail = signers.check(state)
    if status == signers.ALIVE and not (state.get("signer_process") or {}).get("started"):
        detail = _not_told_apart(state)
    elif status == signers.ALIVE:
        for sig, wait_s in ((signal.SIGTERM, TERM_WAIT_S), (signal.SIGKILL, KILL_WAIT_S)):
            pid = state["signer_process"]["pid"]
            try:
                status, detail = signers.check(state)               # right before each signal
                if status != signers.ALIVE:
                    break
                sent = {"signal": sig.name, "at": now_iso(), "by": by}
                os.kill(pid, sig)
                signals.append(sent)
            except ProcessLookupError:                              # it ended after the check
                pass
            except OSError as exc:
                status, detail = signers.UNKNOWN, f"{sig.name} to pid {pid} failed: {exc}"
                break
            status, detail = _wait(state, wait_s)
            if status == signers.ENDED:
                break
        if status == signers.ALIVE:
            detail = f"pid {pid} still lives after SIGTERM and SIGKILL"
    gone, known = status == signers.ENDED, state.get("signer_process") or {}
    state["signer_end"] = {
        "result": "ended" if gone else "incomplete", "by": signals[-1]["by"] if signals else NOBODY,
        "pid": known.get("pid"), "started": known.get("started"), "signals": signals, "at": now_iso(),
        "proof": detail if gone else None, "why": None if gone else detail,
        "log_stop": signers.last_stop(state) if gone else None}
    state["signer"] = signers.signer_state(state)


def start(agent: "Agent") -> threading.Thread:
    """`end` for the agent, on a thread: it may take 15 s, and a verb waits 30 s for the agent's last steps in all."""
    thread = threading.Thread(target=agent.attempt, daemon=True,
                              args=("end the signer", lambda: end(agent.state, "tc-run agent")))
    thread.start()
    return thread


def _wait(state: dict[str, Any], wait_s: float) -> tuple[str, str]:
    limit = time.monotonic() + wait_s
    while True:
        found = signers.check(state)
        if found[0] == signers.ENDED or time.monotonic() >= limit:
            return found
        time.sleep(0.05)


def _not_told_apart(state: dict[str, Any]) -> str:
    known = state.get("signer_process")
    why = f"its start time was not recorded at `start`: {known.get('why')}" if known else \
        "this run directory is from before tc-run recorded the signer's start time"
    pid = (known or {}).get("pid") or signers.last_start(state["signer_log"]).get("pid")
    return f"{why}; so tc-run sent no signal. Check pid {pid} with ps, then end it by hand: kill {pid}"


def said(state: dict[str, Any]) -> str | None:
    """The one line about the end, for the verbs; `None` when there is none on record."""
    if not (rec := state.get("signer_end")):
        return None
    if rec["result"] != "ended":
        return f"incomplete: {rec['why']}"
    sent = ", ".join(f"{s['signal']} at {s['at']}" for s in rec["signals"]) or "it was gone before any signal"
    return f"ended by {rec['by']} ({sent}); proven at {rec['at']}: {rec['proof']}"
