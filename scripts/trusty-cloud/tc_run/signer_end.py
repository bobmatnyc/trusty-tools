"""tc-run ends the signer of its own run, and proves that it is gone (#14626).

Why: a signer that lives on can sign paid calls until its own deadline, and nothing on the node can end it.
What: `end` is the last step of a run: the link is cut, the work saved and the node cleaned before it. It sends SIGTERM, on
which the signer waits for its calls in flight and logs its last lines, and SIGKILL only to one that stays. Right before
each signal `signers.check` reads the process again: only the pid that `start` recorded, with the start time it
recorded and a signer's command, gets one. `state["signer_end"]` says who ended it, when, and what proves it.
#14692: `hold` is for the crash that no code of tc-run survives: the kernel closes the driver's connection, and the signer
ends itself. `end` then sends no signal unless the signer needs longer than its own end takes. A signer has one driver, so
only the run that holds it, or held it, may signal it: `claim` records that, and `end` asks first when it is not on record.
Test: `tests.test_signer_end`, `tests.test_signer_end_guard`, `tests.test_crash_end`.
"""
# #14626: the signer's end.

from __future__ import annotations

import http.client
import os
import signal
import threading
import time
from typing import TYPE_CHECKING, Any, Callable

from . import signers
from .nodes import NodeError
from .rundir import now_iso

if TYPE_CHECKING:
    from .agent import Agent

TERM_WAIT_S = 10.0          # the signer itself waits up to 5 s for calls in flight (tc_signer.STOP_GRACE)
KILL_WAIT_S = 5.0
LOOK_S = 3.0                # how long a look that gets no answer is repeated
HOLD_S = 3.0
NOBODY = "not tc-run"
DRIVER_PATH, DRIVER_GONE = "/tc-run/driver", "driver_gone"      # #14692: as in signer/tc_signer.py
HELD, ENDING = 409, 400     # its answers when another driver has it, and when it is ending already
BY_ITSELF = "the signer itself: driver gone"


class NotHeld(NodeError):
    """The signer did not take this driver; `status`: its HTTP answer, or `None` without one."""

    def __init__(self, text: str, status: int | None = None) -> None:
        super().__init__(text)
        self.status = status


def hold(state: dict[str, Any]) -> http.client.HTTPConnection:
    """#14692: the connection whose end ends the signer. The caller keeps it for its life; no child process inherits it.

    An error when the signer does not hold it too (an old one answers 403): such a signer would outlive a crash. A signer that
    does not answer is asked again for `HOLD_S`: when it was replaced, `stops.SignerWatch` ends the run in that time and says so.
    """
    limit = time.monotonic() + HOLD_S
    while True:
        conn = http.client.HTTPConnection("127.0.0.1", int(state.get("signer_port") or 8711), timeout=10)
        try:
            conn.request("GET", DRIVER_PATH)
            reply = conn.getresponse()
            reply.read()
            break
        except (OSError, http.client.HTTPException) as exc:
            conn.close()
            if time.monotonic() >= limit:
                raise NotHeld(f"the signer takes no connection of this driver: {type(exc).__name__}: {exc}") from exc
            time.sleep(0.2)
    if reply.status != 200 or conn.sock is None:
        conn.close()
        why = f"answered HTTP {reply.status}" if reply.status != 200 else "did not keep the connection"
        what = "another run's driver holds it" if reply.status == HELD else "it would outlive a crash of the driver"
        raise NotHeld(f"the signer {why} when this driver asked to hold it: {what}; "
                      f"start a new signer from this checkout (log {state.get('signer_log')})", reply.status)
    return conn


def claim(state: dict[str, Any], save: Callable[[], None]) -> http.client.HTTPConnection:
    """`hold`, with the answer on disk at once: `signer_held`, or `signer_other` for a signer that another driver holds.

    The latter is not this run's: no `signer_process` stays that a verb could signal, and its calls are not this run's cost.
    """
    try:
        conn = hold(state)
    except NotHeld as exc:
        if exc.status == HELD:
            state["signer_other"], state["signer_process"] = {**(state.get("signer_process") or {}), "why": str(exc)}, None
            state["signer"] = None
            save()
        raise
    state["signer_held"] = True
    try:
        save()
    except BaseException:
        conn.close()
        raise
    return conn


def ended(state: dict[str, Any]) -> bool:
    """Whether the signer's end is on record, or the run has no signer of its own."""
    return not signers.has_own(state) or (state.get("signer_end") or {}).get("result") == "ended"


def end(state: dict[str, Any], by: str, save: Callable[[], None]) -> None:
    """End the run's signer, and record it in `signer_end`; a proven end on record stays as it is.

    `save` puts each signal on disk at once: after a kill of this process, the next verb still says who sent it.
    """
    if ended(state):
        return
    signals = list((state.get("signer_end") or {}).get("signals") or [])       # of an earlier try
    status, detail = _look(state)
    if status == signers.ALIVE and signers.last_line(state, "ending").get("reason") == DRIVER_GONE:
        status, detail = _wait(state, TERM_WAIT_S)                  # #14692: it ends itself; a signal would add nothing
    if status == signers.ALIVE and not (state.get("signer_process") or {}).get("started"):
        detail = _not_told_apart(state)
    elif status == signers.ALIVE and state.get("signer_held") is False:         # a run from before #14692 has no such key
        try:
            held = claim(state, save)                               # it stays open until the signals are sent
        except NotHeld as exc:
            if ended(state):
                return                                              # another run's
            status, detail = _wait(state, TERM_WAIT_S if exc.status == ENDING else 0)
            if status == signers.ALIVE:
                detail = _not_shown_own(state, exc)
        else:
            status, detail = _signal(state, by, save, signals)
            held.close()
    elif status == signers.ALIVE:
        status, detail = _signal(state, by, save, signals)
    _record(state, status, detail, signals)
    # An unanswered look is not repeated here: a `ps` that hangs takes 10 s each time, and a verb waits 30 s for the agent.
    state["signer"] = signers.signer_state(state) if status != signers.UNKNOWN else f"unknown ({detail})"


def _signal(state: dict[str, Any], by: str, save: Callable[[], None], signals: list[dict[str, str]]) -> tuple[str, str]:
    """SIGTERM, then SIGKILL to a signer that stays; each one sent is added to `signals`."""
    status, detail = signers.ALIVE, ""
    for sig, wait_s in ((signal.SIGTERM, TERM_WAIT_S), (signal.SIGKILL, KILL_WAIT_S)):
        pid = state["signer_process"]["pid"]
        try:
            status, detail = _look(state)                           # right before each signal
            if status != signers.ALIVE:
                return status, detail
            sent = {"signal": sig.name, "at": now_iso(), "by": by}
            os.kill(pid, sig)
            signals.append(sent)
            _record(state, signers.UNKNOWN, f"{sig.name} was sent; what it did is not known yet", signals)
            save()
        except ProcessLookupError:                                  # it ended after the check
            pass
        except OSError as exc:
            return status, f"{sig.name} to pid {pid} failed: {exc}"
        status, detail = _wait(state, wait_s)
        if status == signers.ENDED:
            return status, detail
    return status, detail or f"pid {pid} still lives after SIGTERM and SIGKILL"


def _record(state: dict[str, Any], status: str, detail: str, signals: list[dict[str, str]]) -> None:
    gone, known = status == signers.ENDED, state.get("signer_process") or {}
    by = signals[-1]["by"] if signals else NOBODY
    if gone and signers.last_line(state, "stop").get("reason") == DRIVER_GONE:      # its last line; one that hung has none
        by = BY_ITSELF
    state["signer_end"] = {
        "result": "ended" if gone else "incomplete", "by": by,
        "pid": known.get("pid"), "started": known.get("started"), "signals": list(signals), "at": now_iso(),
        "proof": detail if gone else None, "why": None if gone else detail,
        "log_stop": signers.last_stop(state) if gone else None}


def start(agent: "Agent") -> threading.Thread:
    """`end` for the agent, on a thread: it may take 25 s, and a verb waits 30 s for the agent's last steps in all."""
    def run() -> None:
        end(agent.state, "tc-run agent", lambda: agent.attempt("save run.json", agent.save))

    thread = threading.Thread(target=agent.attempt, args=("end the signer", run), daemon=True)
    thread.start()
    return thread


def _look(state: dict[str, Any]) -> tuple[str, str]:
    """`signers.check`, repeated while it is `unknown`: one failed `ps` must not leave the signer alive."""
    limit, first = time.monotonic() + LOOK_S, True
    while True:
        found = signers.check(state)
        if found[0] != signers.UNKNOWN or not first and time.monotonic() >= limit:
            return found
        first = False                                               # a `ps` that hangs can take longer than LOOK_S
        time.sleep(0.05)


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
    line = signers.last_start(state["signer_log"], (state.get("stop") or {}).get("at") or "Z")       # as `signers.check`
    if line.get("time", "") > (state.get("times") or {}).get("started", "Z"):
        return f"{why}; so tc-run sent no signal. The signer that lives started after this run did, so it can be a later " \
               f"run's: end it only when no run uses it; its log is {state['signer_log']}"
    pid = (known or {}).get("pid") or line.get("pid")
    return f"{why}; so tc-run sent no signal. Check pid {pid} with ps, then end it by hand: kill {pid}"


def _not_shown_own(state: dict[str, Any], why: Exception) -> str:
    pid = state["signer_process"]["pid"]
    return f"this run never held it, and now {why}. It can be another run's, so tc-run sent no signal. When no run uses it, " \
           f"check pid {pid} with ps, then end it by hand: kill {pid}"


def said(state: dict[str, Any]) -> str | None:
    """The one line about the end, for the verbs; `None` when there is none on record."""
    if not (rec := state.get("signer_end")):
        return None
    if rec["result"] != "ended":
        return f"incomplete: {rec['why']}"
    sent = ", ".join(f"{s['signal']} at {s['at']}" for s in rec["signals"]) or "gone, with no signal of tc-run on record"
    return f"ended by {rec['by']} ({sent}); proven at {rec['at']}: {rec['proof']}"
