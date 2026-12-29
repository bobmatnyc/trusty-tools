#!/usr/bin/env python3
"""perf_alert_deliver.py - send due perf alerts to the Architect inbox, once each (#14231).

Why: the perf timer and its health checks must tell the Architect of a change
of state once, not once per tick, and must not lose one when a send fails.
What: reads `<state-dir>/alerts-due.jsonl` (append-only; fields id, ts, check,
change "bad" or "recovered", text) and runs, for each id not yet delivered,
  <bin> notify --kind blocker|fyi --session tm-performance-monitoring "<line>"
with ARCHITECT_INBOX_DIR set. "bad" is a blocker, "recovered" an fyi; the line
ends in `[<id>]`. `<state-dir>/alerts-sent.jsonl` gets {id, state: "sending"}
before a send and {id, state: "sent"} after exit 0. Any other exit leaves the
line due for the next run, and later lines of the same check wait behind it.
A kill between the send and its record leaves "sending". The next run then
looks for `[<id>]` in the inbox's pm-messages.jsonl: found means delivered,
not found means it is sent again. So this errs towards sending twice, and only
when that file was rotated or removed in between.
Usage: perf_alert_deliver.py --state-dir DIR --bin FILE --inbox DIR
Exit: 0 nothing left due, 10 a line of the due file is unreadable, 20 failed
(missing binary or inbox, or a send failed). The last stdout line says why.
Test: `perf_timer_selftest.sh` and scripts/tests/test_perf_health_checks.py
(fake binary only).
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

SESSION = "tm-performance-monitoring"
KIND = {"bad": "blocker", "recovered": "fyi"}
SEND_TIMEOUT_S = 20
MAX_TEXT = 600


def read_lines(path: Path) -> list[str]:
    return path.read_text(errors="replace").splitlines() if path.exists() else []


def record(path: Path, ident: str, state: str) -> None:
    """Append one state row and force it to disk; a torn last line is closed first."""
    row = json.dumps({"id": ident, "state": state}) + "\n"
    with open(path, "ab+") as fh:
        if fh.tell() > 0:
            fh.seek(-1, os.SEEK_END)
            if fh.read(1) != b"\n":
                row = "\n" + row
        fh.write(row.encode())
        fh.flush()
        os.fsync(fh.fileno())


def load_due(path: Path) -> tuple[dict[str, dict], int]:
    """Due rows by id, first one wins, and the number of unreadable lines."""
    due: dict[str, dict] = {}
    bad = 0
    for line in read_lines(path):
        if not line.strip():
            continue
        try:
            row = json.loads(line)
            if row["change"] not in KIND or not str(row["id"]) or not str(row["text"]):
                raise ValueError
        except (ValueError, KeyError, TypeError):
            bad += 1
            continue
        due.setdefault(str(row["id"]), row)
    return due, bad


def load_states(path: Path) -> dict[str, str]:
    states: dict[str, str] = {}
    for line in read_lines(path):
        try:
            row = json.loads(line)
            states[row["id"]] = row["state"]
        except (ValueError, KeyError, TypeError):
            continue  # torn by a kill; the row before it still holds
    return states


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--state-dir", required=True, type=Path)
    ap.add_argument("--bin", required=True)
    ap.add_argument("--inbox", required=True)
    args = ap.parse_args()

    sent_path = args.state_dir / "alerts-sent.jsonl"
    due, bad_lines = load_due(args.state_dir / "alerts-due.jsonl")
    states = load_states(sent_path)
    todo = {i: r for i, r in due.items() if states.get(i) != "sent"}

    if not args.bin or not os.access(args.bin, os.X_OK):
        print("inbox command missing: %s; %d due" % (args.bin or "(not set)", len(todo)))
        return 20
    if not args.inbox or not Path(args.inbox).is_dir():
        print("inbox location missing: %s; %d due" % (args.inbox or "(not set)", len(todo)))
        return 20

    messages = Path(args.inbox) / "pm-messages.jsonl"
    env = dict(os.environ, ARCHITECT_INBOX_DIR=args.inbox)
    sent, failures = 0, []
    held: set[str] = set()  # checks with an unsent line; a later one must not overtake it
    for ident, row in todo.items():
        if str(row.get("check")) in held:
            continue
        tag = "[%s]" % ident
        if states.get(ident) == "sending" and any(tag in line for line in read_lines(messages)):
            record(sent_path, ident, "sent")
            continue
        text = " ".join(str(row["text"]).split())[:MAX_TEXT]
        line = "perf-monitoring %s: %s %s" % (row["change"], text, tag)
        record(sent_path, ident, "sending")
        try:
            run = subprocess.run([args.bin, "notify", "--kind", KIND[row["change"]], "--session", SESSION, line],
                                 env=env, capture_output=True, text=True, timeout=SEND_TIMEOUT_S)
        except subprocess.TimeoutExpired:
            failures.append("timeout after %ds" % SEND_TIMEOUT_S)
            held.add(str(row.get("check")))
            continue
        except OSError as exc:
            failures.append(type(exc).__name__)
            break
        if run.returncode != 0:
            failures.append("exit %d %s" % (run.returncode, " ".join(run.stderr.split())[:200]))
            held.add(str(row.get("check")))
            continue
        record(sent_path, ident, "sent")
        sent += 1
    left = sum(1 for s in map(load_states(sent_path).get, due) if s != "sent")
    tail = "%d sent, %d due" % (sent, left)
    if bad_lines:
        tail += ", %d unreadable lines" % bad_lines
    if failures:
        print("send failed: %s; %s" % (failures[0], tail))
        return 20
    print(tail)
    return 10 if bad_lines else 0


if __name__ == "__main__":
    sys.exit(main())
