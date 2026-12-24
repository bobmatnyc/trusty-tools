"""Runs a ledger script and records when it waits for, and when it takes, the ledger lock.

Usage: lock_probe.py <scripts dir> <script.py> <args...>

Why: a process blocked in `flock` says nothing, so a test could only sleep and hope (#12294).
What: wraps `fcntl.flock` for `.lock`. A non-blocking try comes first: when the kernel refuses it, the
line "python blocked" goes to $LOCK_PROBE_EVENTS. The script's own call then runs unchanged, and
"python acquired" follows it. With $LOCK_PROBE_GO set, the script then keeps the lock until that file
exists (at most HOLD_S, then it exits 1 with nothing written). A script that takes no lock records nothing.
Test: tests/ledger_lock_exclusion.rs
"""
import fcntl
import os
import runpy
import sys
import time

HOLD_S = 120
scripts, script, argv = sys.argv[1], sys.argv[2], sys.argv[3:]
events, go = os.environ["LOCK_PROBE_EVENTS"], os.environ.get("LOCK_PROBE_GO")
_flock = fcntl.flock


def event(text):
    fd = os.open(events, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o644)
    try:
        os.write(fd, (text + "\n").encode())
    finally:
        os.close(fd)


def flock(f, op):
    if os.path.basename(str(getattr(f, "name", ""))) != ".lock" or not op & fcntl.LOCK_EX:
        return _flock(f, op)
    try:
        _flock(f, op | fcntl.LOCK_NB)
    except BlockingIOError:
        event("python blocked")
        _flock(f, op)
    event("python acquired")
    if go:
        end = time.monotonic() + HOLD_S
        while not os.path.exists(go):
            if time.monotonic() > end:
                sys.exit("lock_probe: never told to go on")
            time.sleep(0.01)


fcntl.flock = flock
sys.path.insert(0, scripts)
path = os.path.join(scripts, script)
sys.argv = [path, *argv]
runpy.run_path(path, run_name="__main__")
