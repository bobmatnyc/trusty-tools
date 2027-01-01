"""Whether a run's records are complete, for every verb that reports them (#14192).

Why: a run is incomplete until its agent has proven the opposite, so that no cause has to be detected or saved.
What: `run.json` starts with `records.state` `open`; only the agent's last save (`Agent.seal`) writes `complete`. The
agent holds an exclusive `flock` on the run directory for its whole life (`hold`); the kernel frees it however the
agent ends. `load` reads `run.json` for a verb: `open` with the agent gone means incomplete, so it ends the run's
tunnel, fails a task that still says `running`, and rewrites `run.json` and both metrics files. `report` runs after
every verb: the note on stderr, and exit 1 when the mark is not on disk or (#14479) the work was lost.
Test: `tests.test_record_seal`, `tests.test_dead_agent`.
"""
# #14192: incomplete records.

from __future__ import annotations

import fcntl
import json
import os
import subprocess
import sys
import time
from typing import Any, Callable

from . import metrics, nodes, ops, recovery, signer_end
from .rundir import RunDir, pid_alive
from .signers import has_own, signer_state

FORMAT = 2
NO_START = "no-start"       # #14192: a file, as `start` may still write run.json; the agent looks under its lock
END_VERBS = ("stop", "teardown", "cleanup", "finalize")      # #14626: with the agent gone, they also end the signer
LOCK_WAIT_S = 45.0          # #14626: longer than another verb needs to end the signer (`signer_end`: at most about 35 s)
UNRECORDED = "the agent ended without recording the run's end; events may be missing"


def hold(rd: RunDir, wait_s: float | None = 0.0) -> int | None:
    """Lock the run directory; the descriptor to close, or `None` when another process holds it for `wait_s`
    (`None`: wait for ever)."""
    fd = os.open(rd.path, os.O_RDONLY)
    limit = time.monotonic() + (wait_s or 0.0)
    while True:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | (0 if wait_s is None else fcntl.LOCK_NB))
            return fd
        except BlockingIOError:
            if time.monotonic() >= limit:
                os.close(fd)
                return None
            time.sleep(0.05)
        except BaseException:
            os.close(fd)
            raise


def hold_if_agent_gone(rd: RunDir, state: dict[str, Any], wait_s: float = 5.0) -> int | None:
    """The run directory's lock when the agent is proven gone, else `None`.

    A dead pid is proof. A live pid may be another process by now, so a free lock is proof too, but only for an agent
    that takes the lock (`agent_lock`); an older one shows the run in its command.
    """
    if not pid_alive(state.get("agent_pid")):
        return hold(rd, wait_s)                 # another verb may be marking the run
    shown = "" if state.get("agent_lock") else nodes.ps("-o", "command=", "-p", str(state["agent_pid"])).stdout
    return hold(rd) if state.get("agent_lock") or shown and rd.path.name not in shown else None


def agent_lives(rd: RunDir) -> bool:
    """Whether an agent of this run may still live. Reads only: unlike `agent_gone`, it keeps no run from starting."""
    fd = hold_if_agent_gone(rd, rd.load())
    if fd is not None:
        os.close(fd)
    return fd is None


def agent_gone(rd: RunDir, state: dict[str, Any]) -> bool:
    """Whether the agent is proven gone."""
    fd = hold_if_agent_gone(rd, state)
    if fd is None:
        return False
    try:
        if not rd.load().get("agent_pid"):      # read again under the lock: no agent has started
            (rd.path / NO_START).touch()
    finally:
        os.close(fd)
    return True


def _running(state: dict[str, Any]) -> list[dict[str, Any]]:
    return [t for t in state.get("tasks") or [] if t.get("status") == "running"]


def _settled(state: dict[str, Any]) -> bool:
    """Nothing to mark even with the agent gone: sealed, never started, or older code's with no task `running`."""
    rec = (state.get("records") or {}).get("state")
    if rec == "open":
        return not state.get("agent_lock") and not state.get("tasks")
    return rec is not None or not _running(state)


def load(rd: RunDir) -> tuple[dict[str, Any], bool]:
    """`run.json`, marked incomplete if its agent ended without a seal; False when the mark could not be saved."""
    state = rd.load()
    if _settled(state):
        return state, True
    fd = hold_if_agent_gone(rd, state)
    if fd is None:
        return state, True
    try:                                        # the lock also keeps two verbs from marking at once
        state = rd.load()                       # the agent may have recorded the end after the first read
        if _settled(state):
            return state, True
        if state.get("tunnel_pid") and (lost := ops.end_tunnel(state)):
            ops.record_cleanup(state, "unproven", "records", lost)
        for task in _running(state):
            task["status"] = "failed"           # `ended` stays unknown: nobody saw it
        state["records"] = {"format": FORMAT, "state": "incomplete", "why": state.get("events_lost") or UNRECORDED}
        if not state.get("stop"):
            state["node_status"], state["node_error"] = "failed", state.get("node_error") or UNRECORDED
        return state, _save(rd, state)
    finally:
        os.close(fd)


def _try_save(rd: RunDir, state: dict[str, Any]) -> None:
    try:
        rd.save(state)
    except OSError as exc:
        _warn(f"run.json could not be saved: {exc}")            # the last save decides the exit code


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


class NotLooked(Exception):
    """#14626: a run's signer could not be looked at; never the same as a signer that has ended."""


def end_signer(rd: RunDir, verb: str) -> tuple[dict[str, Any], bool] | None:
    """#14626: end the signer of a run whose agent is gone, if its end is not on record yet, and save that.

    Returns the run's state and whether it is saved; `None` only for a run with no signer of its own, and for a `finalize` that the
    living agent answered. Raises `NotLooked` when an agent or another verb still has the run, or on an error.
    Test: `tests.test_signer_end.CrashTest`, `tests.test_signer_end_guard`.
    """
    state = rd.load()
    if not has_own(state):
        return None
    if signer_end.ended(state):
        return state, True
    try:
        # With no pid on record an agent may be starting; the verb has waited 30 s for that already (`_wait_agent_gone`).
        wait_s = LOCK_WAIT_S if state.get("agent_pid") else 1.0
        fd = hold_if_agent_gone(rd, state, wait_s)
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        raise NotLooked(exc) from exc
    if fd is None:
        if pid_alive(state.get("agent_pid")):
            if verb == "finalize":
                return None
            raise NotLooked("the run's agent may still live")
        raise NotLooked(f"another verb, or an agent that is starting, holds the run's lock for more than {wait_s:g} s; "
                        f"run `tc-run {verb}` again")
    try:                                        # the lock also keeps two verbs from ending it at once
        state = rd.load()
        if not state.get("agent_pid"):
            (rd.path / NO_START).touch()        # as `agent_gone`: no agent starts on a signer that is gone
        signer_end.end(state, f"tc-run {verb}", lambda: _try_save(rd, state))
        return state, _save(rd, state)
    finally:
        os.close(fd)


def end_signers(runs: list[RunDir], verb: str) -> bool:
    """#14626: `end_signer` for `cleanup --all`: whether each run's signer is proven ended; names each that is not."""
    good = True
    for rd in runs:
        try:
            held = end_signer(rd, verb)
        except Exception as exc:  # noqa: BLE001 - the other runs' signers must still end
            good = _warn(f"{rd.path.name}: its signer was not looked at: {exc}")
            print(f"{rd.path.name} signer=unknown (not looked at)\nfully_decommissioned=no: {exc}")
            continue
        if held and held[0]["signer"] != "ended":
            print(f"{rd.path.name} signer={held[0]['signer']}\nfully_decommissioned=no: {signer_why(held[0])}")
        good = good and (held is None or held[1] and held[0]["signer"] == "ended")
    return good


def each(runs: list[RunDir], step: Callable[[RunDir], bool]) -> bool:
    """`step` for each run of `cleanup --all`; an error names its run, counts as false and stops no other run (#14626)."""
    good = True
    for rd in runs:
        try:
            good = step(rd) and good
        except Exception as exc:  # noqa: BLE001 - e.g. a run.json that is cut, or a full disk
            good = _warn(f"{rd.path.name}: {type(exc).__name__}: {exc}")
    return good


def settle(rd: RunDir) -> bool:
    """For `cleanup --all`, once nothing is left on the node: record that in a run which was not proven clean."""
    state, saved = load(rd)
    if ((state.get("cleanup") or {}).get("result") in ("unproven", "leftovers")
            or not state.get("stop") and recovery.unsaved(state, rd)) and state.get("node") == "evo":
        ops.cleanup(state, rd, nodes.make_node(state, rd), state["run_id"])
        rd.save(state)
    return saved


def tell_work(rd: RunDir) -> bool:
    """For `cleanup --all`: whether the run's work is safe; prints what was lost."""
    if text := recovery.text(load(rd)[0]):
        print(f"{rd.path.name} work={text}")
    return not text


def signer_why(state: dict[str, Any]) -> str:
    """Why the signer is not proven ended."""
    why = (state.get("signer_end") or {}).get("why")
    return why or "the signer is not proven ended (a spent budget signs nothing, but lives until its deadline)"


def report(rd: RunDir, verb: str) -> int:
    """After every verb: name an incomplete run on stderr; 1 when that is not on disk. The signer: read again, for the
    verbs that end or check a run."""
    state, saved = load(rd)
    held, blind = None, None
    try:
        held = end_signer(rd, verb) if verb in END_VERBS else None      # #14626: the last step of the verb
    except NotLooked as exc:
        blind = f"its signer was not looked at: {exc}"
        _warn(f"{rd.path.name}: {blind}")
    if held:
        state, saved = held[0], held[1] and saved
    why = metrics.incomplete(state)
    if why:
        _warn(f"records incomplete: {why}; calls, latency, tokens and cost are unknown")
    checks = verb in ("status", "stop", "teardown", "cleanup")
    lost = recovery.text(state) if checks or verb == "finalize" else None
    if lost:                                    # #14479: `status` only reports, so its exit code stays
        print(f"work={lost}")
    if checks and (other := state.get("signer_other")):         # #14692
        print(f"signer=none (pid {other.get('pid')} is another run's: tc-run sends it no signal)")
    signer = signer_state(state) if checks or held or blind else None
    if signer:
        print(f"signer={signer}")
        if end := signer_end.said(state):
            print(f"signer_end={end}")
        if blind or signer != "ended" and (state.get("cleanup") or held):
            print(f"fully_decommissioned=no: {blind or signer_why(state)}")
    if signer == "ended" and saved and rd.metrics.exists() and not agent_lives(rd):
        # #14193: a call that the stop cut is logged after the run's last write; now the signer's account is final.
        new = metrics.build(state, rd.read_events(), ops.load_transcript(rd))["cost"]
        if new != json.loads(rd.metrics.read_text()).get("cost"):
            saved = _save(rd, state)
    if why and saved and not (rd.path / "metrics.json").exists() and agent_gone(rd, state):
        saved = _save(rd, state)                # the verb's own mark could not replace the figures
    alive = blind or signer not in (None, "ended") and verb in END_VERBS
    return 0 if saved and (not (lost or alive) or verb == "status") else 1
