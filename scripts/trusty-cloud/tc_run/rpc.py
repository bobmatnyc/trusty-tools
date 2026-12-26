"""Line-delimited JSON-RPC 2.0 over a child process's stdio (#14140).

Why: `tcode serve --stdio` speaks NDJSON JSON-RPC on one long-lived pipe:
responses and `session.event` notifications interleave on stdout
(`crates/trusty-code/src/serve/transport.rs`). The pipe dispatches one
request at a time, so a call that blocks (`session.cancel` waits for the
run to stop) holds the line until it answers.
What: `RpcPipe` writes requests with rising ids, matches responses by id,
and hands every notification to `on_notify` on the reader thread. At EOF
every waiting call fails and `on_eof` runs once. #14192: a call's timeout
covers the write too, as a node that stops reading blocks it. Any other error
on the reader thread closes the pipe and goes to `on_fail`.
Test: `tests.test_flow.FlowTest.test_full_rehearsal_flow` (through the agent), `tests.test_no_reply`.
"""
# #14140: JSON-RPC pipe to the node.

from __future__ import annotations

import json
import queue
import subprocess
import threading
from typing import Any, Callable


class RpcError(Exception):
    """A JSON-RPC error answer, or a pipe that closed before answering."""

    def __init__(self, message: str, code: int | None = None, data: Any = None) -> None:
        super().__init__(message)
        self.code = code
        self.data = data


class NoReply(RpcError):
    """#14192: nothing came back and the pipe is not known to be closed; the node may be acting on the request."""


class RpcPipe:
    """A JSON-RPC client over `proc`'s stdin and stdout."""

    def __init__(
        self,
        proc: subprocess.Popen[bytes],
        on_notify: Callable[[dict[str, Any]], None],
        on_eof: Callable[[int | None], None],
        on_fail: Callable[[Exception], None] | None = None,
    ) -> None:
        self.proc = proc
        self._on_notify = on_notify
        self._on_eof = on_eof
        self._on_fail = on_fail
        self._next_id = 1
        self._waiting: dict[int, queue.Queue[dict[str, Any]]] = {}
        self._lock = threading.Lock()
        self._wlock = threading.Lock()
        self.closed = False
        self.garbled = False
        self._reader = threading.Thread(target=self._read_loop, name="rpc-reader", daemon=True)
        self._reader.start()

    def call(self, method: str, params: dict[str, Any], timeout: float = 60.0) -> Any:
        """Send one request and wait for its answer; raise `RpcError` on an error, `NoReply` when none came."""
        box: queue.Queue[dict[str, Any]] = queue.Queue(maxsize=1)
        with self._lock:
            if self.closed:
                raise RpcError(f"{method}: the node pipe is closed")
            req_id = self._next_id
            self._next_id += 1
            self._waiting[req_id] = box
        line = json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params})
        threading.Thread(target=self._write, args=(req_id, line), name="rpc-writer", daemon=True).start()
        try:
            answer = box.get(timeout=timeout)
        except queue.Empty as exc:
            with self._lock:
                self._waiting.pop(req_id, None)
            raise NoReply(f"{method}: no reply came within {timeout:g} s") from exc
        if "unsent" in answer:
            raise NoReply(f"{method}: no reply can come, the request was not sent: {answer['unsent']}")
        if "error" in answer:
            err = answer["error"] or {}
            raise RpcError(
                f"{method}: {err.get('message', err)}", err.get("code"), err.get("data")
            )
        return answer.get("result")

    def _write(self, req_id: int, line: str) -> None:
        """Write one request, unless its caller gave up while an earlier write held the pipe."""
        # The write lock is separate, so a blocked write never stops the reader.
        with self._wlock:
            with self._lock:
                if req_id not in self._waiting:
                    return
            try:
                assert self.proc.stdin is not None
                self.proc.stdin.write(line.encode() + b"\n")
                self.proc.stdin.flush()
            except (OSError, ValueError) as exc:
                with self._lock:
                    box = self._waiting.pop(req_id, None)
                if box is not None:
                    box.put({"unsent": str(exc)})

    def close(self) -> None:
        """Close the child's stdin; `tcode serve --stdio` stops at EOF."""
        with self._wlock:
            if self.proc.stdin and not self.proc.stdin.closed:
                try:
                    self.proc.stdin.close()
                except OSError:
                    pass

    def end(self, limit_s: float) -> None:
        """#14192: close the pipe, wait for the child and for the last line it wrote; kill it after `limit_s`."""
        threading.Thread(target=self.close, daemon=True).start()        # a write that hangs holds the pipe's lock
        try:
            self.proc.wait(timeout=limit_s)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        self._reader.join(limit_s)

    def ended(self) -> bool:
        """Whether every line the child wrote was read."""
        return not self._reader.is_alive()

    def _read_loop(self) -> None:
        try:
            rc = self._read()
        except Exception as exc:  # noqa: BLE001 - #14192: with no reader every event and answer is lost
            self.closed = True                  # before `on_fail`: this thread cannot answer a call it makes
            try:
                if self._on_fail is not None:
                    self._on_fail(exc)
            finally:
                self._fail_waiting(f"the node pipe can no longer be read: {exc}")
            return
        self._fail_waiting(f"node pipe closed (exit {rc})")
        self._on_eof(rc)

    def _fail_waiting(self, why: str) -> None:
        with self._lock:
            self.closed = True
            waiting = list(self._waiting.values())
            self._waiting.clear()
        for box in waiting:
            box.put({"error": {"message": why}})

    def _read(self) -> int:
        """Hand out answers and events until EOF; the child's exit code."""
        assert self.proc.stdout is not None
        for raw in self.proc.stdout:
            line = raw.strip()
            if not line:
                continue
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                self.garbled = True             # #14192: tcode logs only to stderr, so this may have been an event
                continue
            if "id" in msg and msg.get("id") is not None and ("result" in msg or "error" in msg):
                with self._lock:
                    box = self._waiting.pop(msg["id"], None)
                if box is not None:
                    box.put(msg)
            elif msg.get("method") == "session.event" and isinstance(msg.get("params"), dict):
                try:
                    self._on_notify(msg["params"])
                except Exception as exc:  # a bad event must not stop the reader
                    print(f"tc-run agent: event handler failed: {exc!r}", flush=True)
        return self.proc.wait()
