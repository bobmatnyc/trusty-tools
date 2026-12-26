"""The signers on this host, from `ps` and their logs (#14192).

Why: a signer that lives on can still spend. It is the operator's process: tc-run reads it, and never ends it.
Test: `tests.test_signer_state`.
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

# #14192: a Python that runs tc_signer.py from any path (or `-m`), not a command that only names the file.
SIGNER = re.compile(r"(?:(?! -).)*?(?:^|/)(?:python|pypy)[^ /]*(?: -[WX] \S+| -(?![cm] )\S+)* "
                    r"(?:-m (?:\S+\.)?tc_signer|(?!-)(?:(?:(?!\.py ).)*/)?tc_signer\.py) .*--p", re.IGNORECASE)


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
            own = os.path.realpath(own_log).endswith("/" + os.path.normpath(log)) or \
                os.path.realpath(log) == os.path.realpath(own_log)
            if not (own and last.get("event") == "start" and last.get("pid") == pid):
                found[pid] = f"pid {pid}, log {log}, {terms(last_start(own_log if own else log), pid)}"
    return found


def signer_state(state: dict[str, Any]) -> str | None:
    """`ended`, `alive (...)` or `unknown (...)`; `None` for a run without a signer.

    A live pid may be another process by now, so its command counts.
    """
    if state.get("model") not in nodes.LINK_MODELS:
        return None
    try:
        # A later start line is another run's signer.
        start = last_start(state["signer_log"], (state.get("stop") or {}).get("at") or "Z")
        pid, commands = int(start["pid"]), processes()
    except (KeyError, TypeError, ValueError, nodes.NodeError) as exc:       # a stop must go on
        return f"unknown ({type(exc).__name__}: {exc}; log {state.get('signer_log')})"
    if not SIGNER.match(commands.get(pid, "")):
        return "ended"
    tunnels = [p for p, cmd in commands.items() if f":127.0.0.1:{start.get('port')} " in cmd + " "]
    reach = f"tunnel pid {tunnels[0]} still reaches it" if tunnels else "no tunnel on this host reaches it"
    return f"alive (pid {pid}, {terms(start, pid)}; {reach})"
