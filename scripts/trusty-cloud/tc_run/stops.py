"""Stop controls the driver runs itself: one `end_run` for every stop (#14140).

Why: a paid run must end the moment any stop fires, without the operator
noticing first: the tunnel ssh exits, the forwarder sidecar exits (tunnel
down, or a silent call cut by its idle timeout), the signer stops or refuses
on budget, the run deadline, or `tc-run stop`.
What: `end_run(agent, by, reason)` runs once per run: `session.cancel`
(short timeout), saves `patch.diff` and the patched tree id from the coding
container, removes the coding, forwarder and test containers and checks the
run label is gone, ends the tunnel ssh by the pid the agent started, and
records `state["stop"]`, `node_status`, `node_error`, `cleanup` and each
running task's status. #14140: when the node does not answer (a node command
fails or times out) the stop is still recorded and metrics written, with
`cleanup: unproven`; `tc-run cleanup` proves it later. `watch_process`
runs `on_exit` when a child the agent started exits. `SignerWatch` tails the
signer's JSON log on the Studio and calls `end_run` on a `stop` line, a
budget or deadline refusal, or when the signer's logged pid is gone.
Test: `tests.test_stops`.
"""
# #14140: stop controls.

from __future__ import annotations

import json
import os
import subprocess
import threading
from typing import TYPE_CHECKING, Any, Callable

from . import nodes
from .nodes import PATCH_SCRIPT, TREE_SCRIPT, NodeError
from .ops import prove_removed, record_cleanup, save_mock_requests
from .rpc import RpcError
from .rundir import now_iso, pid_alive

if TYPE_CHECKING:
    from .agent import Agent

CANCEL_TIMEOUT_S = 20.0
SIGNER_POLL_S = 0.5
SIGNER_STOP_REFUSALS = {"budget_exhausted", "deadline_passed"}


def end_run(agent: "Agent", by: str, reason: str) -> dict[str, Any]:
    """Stop the run now; idempotent. `by` is operator|tunnel|forwarder|signer|deadline."""
    with agent.lock:
        if agent.state.get("stop"):
            return agent.state["stop"]
        agent.ending = True
        agent.expect_exit = True
    agent.log(f"stop by {by}: {reason}")
    cancelled = None
    sid = agent.state.get("session_id")
    if agent.pipe is not None and not agent.pipe.closed and sid:
        try:
            cancelled = (agent.pipe.call("session.cancel", {"session_id": sid}, timeout=CANCEL_TIMEOUT_S)
                         or {}).get("status")
        except RpcError as exc:
            agent.log(f"cancel failed: {exc}")
    patch_saved = save_patch(agent)
    cleanup, _, detail = prove_removed(agent.node, agent.log)
    agent.end_link(remote=cleanup != "unproven")      # an unreachable node is not asked again
    record = {"by": by, "reason": reason, "at": now_iso(), "cancel": cancelled, "patch_saved": patch_saved,
              "cleanup": cleanup}
    with agent.lock:
        task_status = "cancelled" if by == "operator" else "failed"
        for task in agent.state["tasks"]:
            if task["status"] == "running":
                task["status"], task["ended"] = task_status, record["at"]
        if by == "operator":
            agent.state["node_status"] = "decommissioning"
        else:
            agent.state["node_status"] = "failed"
            agent.state["node_error"] = f"stopped by {by}: {reason}"
        agent.state["times"]["ended"] = agent.state["times"].get("ended") or record["at"]
        record_cleanup(agent.state, cleanup, "stop", detail)
        if cleanup == "unproven":                       # metrics.json schema 1: the teardown check failed
            agent.state["node_status"] = "failed"
            agent.state["teardown"] = {"result": "failed", "leftover": None, "at": record["at"]}
        agent.state["stop"] = record
        agent.save()
    agent.write_metrics()
    return record


def save_patch(agent: "Agent") -> bool:
    """Keep the coder's change before its container goes; finalize reads it back."""
    try:
        patch = agent.node.shell(PATCH_SCRIPT, timeout=nodes.NODE_CMD_TIMEOUT_S)
        tree = agent.node.shell(TREE_SCRIPT, timeout=nodes.NODE_CMD_TIMEOUT_S).decode().strip() or None
    except (NodeError, subprocess.TimeoutExpired, OSError) as exc:
        agent.log(f"patch not saved: {exc}")
        return False
    agent.rd.patch.write_bytes(patch)
    with agent.lock:
        agent.state["patch"] = {"tree": tree, "bytes": len(patch)}
    save_mock_requests(agent.state, agent.rd, agent.node)  # #14140: before the container goes
    return True


def watch_process(name: str, proc: subprocess.Popen[bytes], on_exit: Callable[[str, int], None]) -> None:
    """Call `on_exit(name, code)` on a thread when `proc` exits."""
    def wait() -> None:
        on_exit(name, proc.wait())

    threading.Thread(target=wait, name=f"watch-{name}", daemon=True).start()


class SignerWatch:
    """Tail the signer's log; end the run when the signer stops, refuses on budget/deadline, or dies."""

    def __init__(self, path: str, on_stop: Callable[[str], None], stop: threading.Event | None,
                 expect_fake: bool = False) -> None:
        self.path, self.on_stop, self.stop, self.expect_fake = path, on_stop, stop, expect_fake
        self.pid: int | None = None
        self.offset = 0

    def check(self) -> str | None:
        """One poll: the stop reason, or None while the signer is serving."""
        if os.path.exists(self.path):
            with open(self.path, encoding="utf-8") as handle:
                handle.seek(self.offset)
                chunk = handle.read()
            done = chunk.rfind("\n") + 1
            self.offset += len(chunk[:done].encode())
            for line in chunk[:done].splitlines():
                reason = self.line_reason(line)
                if reason:
                    return reason
        if self.pid is not None and not pid_alive(self.pid):
            return f"signer process {self.pid} is gone"
        return None

    def line_reason(self, line: str) -> str | None:
        try:
            rec = json.loads(line)
        except json.JSONDecodeError:
            return None
        event = rec.get("event")
        if event == "start":
            self.pid = rec.get("pid")
            if rec.get("upstream_fake") is not self.expect_fake:   # #14140: a signer restarted on the other upstream
                want = "a fake upstream" if self.expect_fake else "the real Bedrock"
                return f"signer started with upstream_fake={rec.get('upstream_fake')}; this run needs {want}"
        elif event == "stop":
            return f"signer stopped ({rec.get('reason')}), spent {rec.get('spent_usd')} USD"
        elif event == "refused" and rec.get("refused") in SIGNER_STOP_REFUSALS:
            return f"signer refused a call: {rec['refused']}, budget left {rec.get('budget_left_usd')} USD"
        return None

    def loop(self) -> None:
        while not self.stop.wait(SIGNER_POLL_S):
            reason = self.check()
            if reason:
                self.on_stop(reason)
                return

    def start(self) -> None:
        threading.Thread(target=self.loop, name="watch-signer", daemon=True).start()


def wait_line(proc: subprocess.Popen[bytes], limit_s: float) -> dict[str, Any] | None:
    """The first JSON line of `proc`'s stdout within `limit_s`, else None."""
    box: list[dict[str, Any]] = []

    def read() -> None:
        assert proc.stdout is not None
        raw = proc.stdout.readline()
        try:
            box.append(json.loads(raw))
        except json.JSONDecodeError:
            pass

    t = threading.Thread(target=read, daemon=True)
    t.start()
    t.join(limit_s)
    return box[0] if box else None


def copy_lines(proc: subprocess.Popen[bytes], path: str) -> None:
    """Append the rest of `proc`'s stdout to `path` on a thread."""
    def copy() -> None:
        assert proc.stdout is not None
        with open(path, "ab") as handle:
            for raw in proc.stdout:
                handle.write(raw)
                handle.flush()

    threading.Thread(target=copy, daemon=True).start()
