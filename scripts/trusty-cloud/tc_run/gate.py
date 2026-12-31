"""The one place that starts a run's processes; closing it is the first act of every stop (#14192).

Why: a stop that ends the processes it finds misses the ones another thread starts a moment later.
What: `spawn` starts the tunnel, the forwarder and tcode's pipe; `run` runs one short command. `close` ends the
tunnel and the forwarder and kills the short commands of every other thread; from then on such a thread gets
`RunEnding` from both. A thread that called `close` may still `run` (it removes the containers), never `spawn`.
The gate's lock is held only to start a process or read the lists, so `close` waits for no slow step.
tcode's pipe stays up for the cancel; `end("serve")` ends it.
Test: `tests.test_stop_paths`.
"""
# #14192: process gate.

from __future__ import annotations

import os
import selectors
import signal
import subprocess
import threading
import time
from typing import Any, Callable

GRACE_S = 10.0
LINKS = ("forwarder", "tunnel")
ERR_KEPT = 4096             # of stderr, when the output has a limit


class RunEnding(Exception):
    """The run is being stopped. Not a `NodeError`: no step may take it for a node's answer and go on."""


class TooLarge(Exception):
    """A command's output passed its limit; the command was killed and nothing of the output is kept."""


def start(argv: list[str], **kw: Any) -> subprocess.Popen[bytes]:
    """Start one long process in its own session."""
    return subprocess.Popen(argv, start_new_session=True, **kw)


class Gate:
    """The processes of one run."""

    def __init__(self) -> None:
        self.lock = threading.RLock()
        self.closed = False
        self.procs: dict[str, subprocess.Popen[bytes]] = {}
        self.killed: list[subprocess.Popen[bytes]] = []         # commands cut by `close`; what they did is not known
        self._commands: dict[subprocess.Popen[bytes], threading.Thread] = {}
        self._stoppers: set[threading.Thread] = set()       # threads, not idents, which are reused

    def _check(self, spawn: bool = False) -> None:
        if self.closed and (spawn or threading.current_thread() not in self._stoppers):
            raise RunEnding("the run is ending")

    def spawn(self, kind: str, starter: Callable[[], subprocess.Popen[bytes]]) -> subprocess.Popen[bytes]:
        """Start and keep the `tunnel`, `forwarder` or `serve` process, unless the gate is closed."""
        with self.lock:
            self._check(spawn=True)
            self.procs[kind] = starter()
            return self.procs[kind]

    def run(self, argv: list[str], stdin: bytes | None = None, timeout: float = 600,
            env: dict[str, str] | None = None, limit: int | None = None) -> subprocess.CompletedProcess[bytes]:
        """Run one command to its end; `RunEnding` when a stop cut it, `TooLarge` above `limit` bytes of stdout."""
        with self.lock:
            self._check()
            proc = start(argv, stdin=subprocess.DEVNULL if stdin is None else subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
            self._commands[proc] = threading.current_thread()
        try:
            out, err = proc.communicate(stdin, timeout) if limit is None else _read(proc, timeout, limit)
        except BaseException:
            _kill_group(proc)
            proc.wait()
            raise
        finally:
            with self.lock:
                del self._commands[proc]
        if proc in self.killed:
            raise RunEnding("the run is ending; its command was cut")
        return subprocess.CompletedProcess(argv, proc.returncode, out, err)

    def close(self) -> None:
        """No worker's process is alive after this, and none can start. Any number of calls."""
        me = threading.current_thread()
        with self.lock:
            self.closed = True
            self._stoppers.add(me)
            cut = [p for p, owner in self._commands.items() if owner not in self._stoppers]
            self.killed += cut
            for proc in cut:
                _kill_group(proc)
        self.end(*LINKS)
        for proc in cut:
            proc.wait()

    def end(self, *kinds: str) -> None:
        """SIGTERM, then SIGKILL after `GRACE_S`; all at once, so one that hangs does not hold the others open."""
        live = [p for p in map(self.procs.get, kinds) if p is not None and p.poll() is None]
        for proc in live:
            proc.terminate()
        limit = time.monotonic() + GRACE_S
        for proc in live:
            try:
                proc.wait(timeout=max(0.0, limit - time.monotonic()))
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def _read(proc: subprocess.Popen[bytes], timeout: float, limit: int) -> tuple[bytes, bytes]:
    """#14479: `communicate` without stdin that never holds more than `limit` bytes of stdout, and only stderr's end."""
    assert proc.stdin is None and proc.stdout is not None and proc.stderr is not None
    out, err, end = bytearray(), b"", time.monotonic() + timeout
    with proc.stdout, proc.stderr, selectors.DefaultSelector() as ready:
        ready.register(proc.stdout, selectors.EVENT_READ)
        ready.register(proc.stderr, selectors.EVENT_READ)
        while ready.get_map():
            left = end - time.monotonic()
            if left <= 0:
                raise subprocess.TimeoutExpired(proc.args, timeout)
            for key, _ in ready.select(left):
                data = os.read(key.fd, 65536)
                if not data:
                    ready.unregister(key.fileobj)
                elif key.fileobj is proc.stderr:
                    err = (err + data)[-ERR_KEPT:]
                elif len(out) + len(data) > limit:
                    raise TooLarge(f"more than {limit} bytes of output")
                else:
                    out += data
        try:
            proc.wait(max(0.0, end - time.monotonic()))
        except subprocess.TimeoutExpired:
            raise subprocess.TimeoutExpired(proc.args, timeout) from None
    return bytes(out), err


def _kill_group(proc: subprocess.Popen[bytes]) -> None:
    """The command and whatever it started locally, which would hold its output pipes open."""
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        proc.kill()                             # it is gone, or a zombie (macOS says EPERM)
