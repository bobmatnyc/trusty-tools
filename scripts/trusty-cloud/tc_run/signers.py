"""The signers on this host, from `ps` and their logs (#14192).

Why: a signer that lives on can still spend. This module only reads; `signer_end` ends the run's own one (#14626).
What: `identify` records at `start` which process is the run's signer: its pid and its start time, as a pid alone can be
another process later. `check` says whether that process is `ended`, `alive` or `unknown`; `ended` needs proof.
Test: `tests.test_signer_state`, `tests.test_signer_end_guard`.
"""
# #14192: signer states.

from __future__ import annotations

import datetime
import json
import os
import re
import subprocess
from typing import Any

from . import nodes
from .rundir import pid_alive

ENDED, ALIVE, UNKNOWN = "ended", "alive", "unknown"
# #14192: a Python that runs tc_signer.py from any path (or `-m`), not a command that only names the file.
SIGNER = re.compile(r"(?:(?! -).)*?(?:^|/)(?:python|pypy)[^ /]*(?: -[WX] \S+| -(?![cm] )\S+)* "
                    r"(?:-m (?:\S+\.)?tc_signer|(?!-)(?:(?:(?!\.py ).)*/)?tc_signer\.py) .*--p", re.IGNORECASE)


def _own_log(command: str, path: str) -> bool:
    """Whether a signer's command names the log `path`; its `--log` may be relative to a folder that `ps` does not show."""
    log = (re.findall(r" --log[ =](.+?)(?= --|$)", command) or [None])[-1]
    return log is not None and (os.path.realpath(path).endswith("/" + os.path.normpath(log)) or
                                os.path.realpath(log) == os.path.realpath(path))


def process(pid: int) -> tuple[str, str, str] | None:
    """(state, start time, command) of `pid` from `ps`; `None` when no process has it. No answer is an error."""
    if not isinstance(pid, int) or pid <= 1:                    # to `kill`, 0 and below are groups
        raise ValueError(f"{pid!r} is no pid of a signer")
    if not pid_alive(pid):
        return None
    proc = nodes.ps("-o", "pid=", "-o", "stat=", "-o", "lstart=", "-o", "command=", "-p", str(pid))
    words = proc.stdout.split(None, 7)
    if proc.returncode != 0 or len(words) < 7 or words[0] != str(pid):
        if not pid_alive(pid):
            return None
        raise nodes.NodeError(f"ps does not show pid {pid}, which lives")
    at = datetime.datetime.strptime(" ".join(words[3:7]), "%b %d %H:%M:%S %Y")          # `nodes.ps` asks for UTC
    return words[1], at.isoformat() + "Z", words[7].strip() if len(words) > 7 else ""


def identify(state: dict[str, Any]) -> dict[str, Any]:
    """#14626: at `start`: the pid in the log's last start line and that process's start time, or why it is not known."""
    known: dict[str, Any] = {"pid": None, "started": None, "why": None}
    try:
        known["pid"] = last_start(state["signer_log"]).get("pid")
        found = process(known["pid"])
        if found is None:
            raise ValueError(f"no process has pid {known['pid']}")
        if not SIGNER.match(found[2]) or not _own_log(found[2], state["signer_log"]):
            raise ValueError(f"pid {known['pid']} is no signer with this log: {found[2][:200]}")
        known["started"] = found[1]
    except (KeyError, TypeError, ValueError, OverflowError, OSError, subprocess.TimeoutExpired, nodes.NodeError) as exc:
        known["why"] = f"{type(exc).__name__}: {exc}"[:400]
    return known


def has_own(state: dict[str, Any]) -> bool:
    """Whether the run has a signer of its own. Not one that another driver holds (#14692): `signer_end.claim` noted that."""
    return state.get("model") in nodes.LINK_MODELS and not state.get("signer_other")


def check(state: dict[str, Any]) -> tuple[str, str]:
    """#14626: `ended` with its proof, `alive`, or `unknown` with the reason, for the run's own signer.

    A run directory from before `signer_process` has only the pid in the log: enough to read, never to signal.
    """
    try:
        known = state.get("signer_process") or {}
        pid, started = known.get("pid"), known.get("started")
        if not started:                                         # a later start line is another run's signer
            pid = last_start(state["signer_log"], (state.get("stop") or {}).get("at") or "Z")["pid"]
        found = process(pid)
        if found is None:
            return ENDED, f"no process has pid {pid}"
        if found[0].startswith("Z"):
            return ENDED, f"pid {pid} has ended; only its parent has not read its exit code"
        signer = bool(SIGNER.match(found[2]))
        if started == found[1]:
            return (ALIVE, "") if signer else (UNKNOWN, f"pid {pid} has the signer's start time, but another command")
        if not started and signer:
            return ALIVE, ""
        if signer and _own_log(found[2], state["signer_log"]):
            return UNKNOWN, f"pid {pid} is a signer with this run's log, but it started at {found[1]}, not at {started}"
        return ENDED, f"pid {pid} is another process now, started at {found[1]}"
    except (KeyError, TypeError, ValueError, OverflowError, OSError, subprocess.TimeoutExpired, nodes.NodeError) as exc:
        return UNKNOWN, f"{type(exc).__name__}: {exc}; log {state.get('signer_log')}"


def last_stop(state: dict[str, Any]) -> dict[str, Any] | None:
    """The `stop` line the run's signer wrote after its own start line; `None` when it was killed before it."""
    rec = last_line(state, "stop")
    return {k: rec.get(k) for k in ("time", "reason", "spent_usd", "calls_in_flight")} if rec else None


def last_line(state: dict[str, Any], event: str) -> dict[str, Any]:
    """The last `event` line after the start line of the run's signer; `{}` without one."""
    pid, mine, found = (state.get("signer_process") or {}).get("pid"), False, {}
    try:
        with open(state["signer_log"], encoding="utf-8") as f:
            for line in f:
                try:
                    rec = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if isinstance(rec, dict) and rec.get("event") == "start":
                    mine = pid is None or rec.get("pid") == pid
                elif isinstance(rec, dict) and rec.get("event") == event and mine:
                    found = rec
    except (KeyError, TypeError, ValueError, OSError):
        return {}
    return found


def last_start(path: str, before: str = "Z") -> dict[str, Any]:
    """The last `start` line of a signer's log, not later than `before` (ISO, UTC, milliseconds); else `{}`."""
    start: dict[str, Any] = {}
    try:
        with open(path, encoding="utf-8") as f:
            for line in f:
                try:
                    rec = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if isinstance(rec, dict) and rec.get("event") == "start" and rec.get("time", "") <= before:
                    start = rec
    except (OSError, ValueError):
        return {}
    return start


def processes() -> dict[int, str]:
    """Each process of this host with its command. A list that is cut off proves nothing, so it is an error."""
    try:
        proc = nodes.ps("-ax", "-o", "pid=,command=")
        rows = [row.strip().partition(" ") for row in proc.stdout.split("\n") if row]
        commands = {int(pid): command for pid, _, command in rows}
        if proc.returncode != 0 or not proc.stdout.endswith("\n") or os.getpid() not in commands:
            raise ValueError("ps gave no complete list")
        return commands
    except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
        raise nodes.NodeError(f"the processes of this host cannot be listed: {exc}") from exc


def terms(start: dict[str, Any], pid: int) -> str:
    """The port and the deadline of the signer `pid`, if `start` is its start line."""
    try:
        if start["pid"] != pid:
            raise ValueError(f"the log names pid {start['pid']}")
        end = datetime.datetime.fromisoformat(start["time"]) + datetime.timedelta(seconds=start["deadline_s"])
        late = ", which has passed" if end < datetime.datetime.now(datetime.timezone.utc) else ""
        return f"port {start['port']}, deadline {end.isoformat(timespec='seconds')}{late}"
    except (KeyError, TypeError, ValueError) as exc:
        return f"port and deadline unknown (no whole start line in its log: {exc})"


def other_signers(own_log: str) -> dict[int, str]:
    """Every signer process on this host, whoever started it, except the one made for the run that starts now.

    That one runs with `--log <own_log>`, and the log's last line is its start line: its pid, and nothing used it yet.
    """
    with open(own_log, encoding="utf-8") as f:
        last, found = json.loads(f.read().splitlines()[-1]), {}
    for pid, command in processes().items():
        if SIGNER.match(command):
            log = (re.findall(r" --log[ =](.+?)(?= --|$)", command) or ["unknown"])[-1]
            own = _own_log(command, own_log)
            if not (own and last.get("event") == "start" and last.get("pid") == pid):
                found[pid] = f"pid {pid}, log {log}, {terms(last_start(own_log if own else log), pid)}"
    return found


def signer_state(state: dict[str, Any]) -> str | None:
    """`ended`, `alive (...)` or `unknown (...)`; `None` for a run without a signer of its own."""
    if not has_own(state):
        return None
    status, detail = check(state)
    if status != ALIVE:
        return ENDED if status == ENDED else f"unknown ({detail})"
    try:
        start, commands = last_start(state["signer_log"], (state.get("stop") or {}).get("at") or "Z"), processes()
    except nodes.NodeError as exc:                              # a stop must go on
        return f"unknown ({type(exc).__name__}: {exc}; log {state.get('signer_log')})"
    pid = (state.get("signer_process") or {}).get("pid") or start["pid"]
    tunnels = [p for p, cmd in commands.items() if f":127.0.0.1:{start.get('port')} " in cmd + " "]
    reach = f"tunnel pid {tunnels[0]} still reaches it" if tunnels else "no tunnel on this host reaches it"
    return f"alive (pid {pid}, {terms(start, pid)}; {reach})"
