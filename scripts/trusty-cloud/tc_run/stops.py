"""Stop controls the driver runs itself: one `end_run` for every stop (#14140).

Why: a paid run must end the moment any stop fires, without the operator
noticing first: the tunnel ssh exits, the forwarder sidecar exits (tunnel
down, or a silent call cut by its idle timeout), the signer stops or refuses
on budget, the run deadline, or `tc-run stop`.
What: `end_run(agent, by, reason)` runs once per run (a second stop waits for
the first and returns its record): closes the gate (`gate.Gate.close`) before it waits for any lock, which ends the
tunnel and forwarder ssh and every worker's node command, so no paid call can start during the slow steps and no
process can start after them, whatever the cause;
then `session.cancel` (short timeout), ends a local serve process, saves `patch.diff` and the patched tree id from the coding
container (when that fails, `recovery.settle` records the work as failed, with its last copy, #14479), removes the coding, forwarder and test containers and checks the
run label is gone, clears the link's socket path, and
records `state["stop"]`, `node_status`, `node_error`, `cleanup` and each
running task's status. #14192: each step runs whatever failed before it (a
full disk, any error); failures go to `stop.errors`. #14140: when the node does not answer (a node command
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

from . import nodes, recovery
from .nodes import NodeError, driver_lead_s
from .ops import prove_removed, record_cleanup, save_mock_requests
from .records import set_metrics_aside
from .rpc import RpcError
from .rundir import now_iso, pid_alive, remaining_s, write_atomic

if TYPE_CHECKING:
    from .agent import Agent

CANCEL_TIMEOUT_S = 20.0
SIGNER_POLL_S = 0.5
# #14472: 10 s of the 60 s lead. Measured on the node: removal 1.6 and 2.5 s, a whole stop with its save 1.7 to 5.1 s.
REMOVAL_SHARE = 6
SIGNER_STOP_REFUSALS = {"budget_exhausted", "deadline_passed"}


def end_run(agent: "Agent", by: str, reason: str, on_cut: Callable[[], None] | None = None) -> dict[str, Any]:
    """Stop the run now; idempotent. `by`: operator|tunnel|forwarder|signer|deadline|node|boot|no-reply|mode-check|
    events|signal|completion.

    `on_cut` runs right after the model link is cut (`Agent.end_failed` records its task there).
    """
    with agent.gate.lock:                       # a worker the cut makes fail must not become the cause
        agent.cause = agent.cause or (by, reason, on_cut)
        agent.ending = agent.expect_exit = True
    # #14192: first for every cause, and before any lock: until the link is down, a slow step leaves time for a paid
    # call. The gate also frees `agent.lock`, which a worker's node command may hold.
    agent.attempt("cut the model link", agent.gate.close)
    with agent.end_lock:                        # #14192: a stop during a stop must not rewrite its reason
        return agent.state.get("stop") or _end_run(agent, *agent.cause)


def _end_run(agent: "Agent", by: str, reason: str, on_cut: Callable[[], None] | None) -> dict[str, Any]:
    with agent.lock:
        running = [t for t in agent.state["tasks"] if t["status"] == "running"]
    agent.log(f"stop by {by}: {reason}")
    if on_cut is not None:
        agent.attempt("record the failure", on_cut)
    cancelled = agent.attempt("cancel the session", lambda: cancel_session(agent))
    agent.attempt("end the local serve process", agent.node.end_serve)
    patch_saved = agent.attempt("save the patch", lambda: save_patch(agent), False)
    if not patch_saved and recovery.unsaved(agent.state, agent.rd):
        agent.completion.note(f"the patch was never saved ({agent.completion.unsaved or 'see the error before this'})")
    cleanup, detail, left = remove_all(agent)
    record = {"by": by, "reason": reason, "at": now_iso(), "cancel": cancelled, "patch_saved": patch_saved,
              "errors": agent.stop_errors}
    if not agent.booted:
        agent.gate.end("serve")                 # #14192: boot may be waiting for an answer that will not come
    with agent.lock:
        task_status = "cancelled" if by == "operator" else "failed"
        for task in running:
            if task["status"] == "running":
                task["status"], task["ended"] = task_status, record["at"]
            elif by == "operator" and task["status"] == "failed":
                task["status"] = task_status            # its call failed because this stop cut the link
                task.pop("ended_as", None)
        if by in ("operator", "completion"):
            agent.state["node_status"] = "decommissioning"
        else:
            agent.state["node_status"] = "failed"
            agent.state["node_error"] = f"stopped by {by}: {reason}"
        agent.state["times"]["ended"] = agent.state["times"].get("ended") or record["at"]
        agent.state["stop"] = record
        settle(agent, cleanup, detail, left)
        agent.attempt("save run.json", agent.save)
    return record


def remove_all(agent: "Agent") -> tuple[str, str | None, list[str] | None]:
    """Remove the containers and the node folder, and prove it with a listing: (result, detail, left)."""
    cleanup, left, detail = agent.attempt("remove the containers", lambda: prove_removed(agent.node, agent.log),
                                       ("unproven", None, "the removal failed; see stop.errors"))
    agent.attempt("end the model link", agent.end_link)
    return cleanup, detail, left


def settle(agent: "Agent", cleanup: str, detail: str | None, left: list[str] | None) -> None:
    """Record what the last listing proved, and write the metrics. #14187: a completed run needs no `teardown` verb."""
    with agent.lock:
        agent.state["stop"]["cleanup"] = cleanup
        record_cleanup(agent.state, cleanup, "stop", detail)
        if cleanup == "unproven":                       # metrics.json schema 1: the teardown check failed
            agent.state["node_status"] = "failed"
            agent.state["teardown"] = {"result": "failed", "leftover": None, "at": now_iso()}
        elif agent.state["stop"]["by"] == "completion":
            agent.state["node_status"] = "decommissioned" if cleanup == "clean" else "failed"
            agent.state["teardown"] = {"result": cleanup, "leftover": left, "at": now_iso()}
        recovery.settle(agent.state, agent.rd, agent.completion.unsaved)
        write_figures(agent)


def write_figures(agent: "Agent") -> None:
    """Write both metrics files; when that fails, the old ones must not stand."""
    problem = agent.write_metrics()
    if problem:
        agent.stop_errors.append(f"write metrics.json failed: {problem}"[:400])
        agent.attempt("set the old metrics.json aside", lambda: set_metrics_aside(agent.rd))


def cancel_session(agent: "Agent") -> str | None:
    """The session's status after `session.cancel`; `None` with no session or no answer."""
    sid = agent.state.get("session_id")
    if agent.pipe is None or agent.pipe.closed or not sid:
        return None
    try:
        limit = min(CANCEL_TIMEOUT_S, max(1.0, remaining_s(agent.state) / 3))        # #14479: the save comes after it
        return (agent.pipe.call("session.cancel", {"session_id": sid}, timeout=limit) or {}).get("status")
    except RpcError as exc:
        agent.log(f"cancel failed: {exc}")
        return None


def save_limit_s(agent: "Agent", strict: bool) -> float:
    """How long the next command of `save_patch` may take (#14472).

    The automatic end (`strict`) has until the deadline's stop, which comes `driver_lead_s` before the deadline. A stop's
    try has `NODE_CMD_TIMEOUT_S`, and leaves `1 / REMOVAL_SHARE` of that lead for the removal, whatever the stop's cause
    (#14479).
    Test: `tests.test_completion.SlowPatchTest`, `tests.test_recovery`.
    """
    left, lead = remaining_s(agent.state), driver_lead_s(agent.state)
    return max(1.0, left - lead if strict else min(nodes.NODE_CMD_TIMEOUT_S, left - lead / REMOVAL_SHARE))


def save_patch(agent: "Agent", strict: bool = False) -> bool:
    """Keep the coder's change before its container goes; finalize reads it back. `strict`: a failure is raised."""
    if agent.completion.patch_saved:
        return True
    if agent.state.get("finalized_at") and (agent.state.get("patch") or {}).get("bytes") is not None:
        return True                             # #14192: finalize saved it, and tested exactly that patch
    try:
        patch, tree = recovery.read(agent.node, agent.state, save_limit_s(agent, strict))
    except (NodeError, subprocess.TimeoutExpired, OSError) as exc:
        if strict:
            raise
        agent.completion.unsaved = agent.completion.unsaved or recovery.reason(exc)
        agent.log(f"patch not saved: {recovery.reason(exc)}")
        return False
    write_atomic(agent.rd.patch, patch)
    with agent.lock:
        agent.state["patch"] = recovery.patch_record(agent.state, tree, len(patch))
        agent.attempt("save run.json", agent.save)      # #14626: at once: a kill in the test step must not hide it
    agent.completion.unsaved = None             # #14472: a stop saved it after it had cut the automatic end's try
    save_mock_requests(agent.state, agent.rd, agent.node, save_limit_s(agent, False))  # #14140: before the container goes
    return True


def watch_process(name: str, proc: subprocess.Popen[bytes], on_exit: Callable[[str, int], None]) -> None:
    """Call `on_exit(name, code)` on a thread when `proc` exits."""
    def wait() -> None:
        on_exit(name, proc.wait())

    threading.Thread(target=wait, name=f"watch-{name}", daemon=True).start()


def signer_id(start: dict[str, Any]) -> dict[str, Any]:
    """#14197: what tells the signer of this `start` line from every other one."""
    return {key: start.get(key) for key in ("pid", "budget_usd", "time")}


class SignerWatch:
    """Tail the signer's log; end the run when the signer stops, refuses on budget/deadline, or dies."""

    def __init__(self, path: str, on_stop: Callable[[str], None], stop: threading.Event | None,
                 expect_fake: bool = False, checked: dict[str, Any] | None = None) -> None:
        self.path, self.on_stop, self.stop, self.expect_fake = path, on_stop, stop, expect_fake
        self.checked, self.seen = checked, False    # #14197: the only signer this run may have, once its line was read
        self.pid: int | None = None
        self.offset = 0
        self.at: str | None = None              # when what `check` found happened; None: now

    def check(self) -> str | None:
        """One poll: the stop reason, or None while the signer is serving."""
        before, self.at = self.at, None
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
        if self.checked and not self.seen:
            self.at = None
            return "the signer that start checked is not in its log any more"
        if self.pid is not None and not pid_alive(self.pid):
            self.at = before                    # some time after the last look
            return f"signer process {self.pid} is gone"
        self.at = now_iso()
        return None

    def line_reason(self, line: str) -> str | None:
        try:
            rec = json.loads(line)
        except json.JSONDecodeError:
            return None
        event, self.at = rec.get("event"), rec.get("time")
        if event == "start":
            self.pid = rec.get("pid")
            if rec.get("upstream_fake") is not self.expect_fake:   # #14140: a signer restarted on the other upstream
                want = "a fake upstream" if self.expect_fake else "the real Bedrock"
                return f"signer started with upstream_fake={rec.get('upstream_fake')}; this run needs {want}"
            if self.seen:                       # its ledger is empty, so together they could pass the budget
                return (f"another signer started (pid {self.pid}, budget {rec.get('budget_usd')} USD); this run's budget is a hard cap, "
                        f"so it may only use the one that start checked (pid {self.checked['pid']})")
            self.seen = self.checked is not None and signer_id(rec) == self.checked
        elif event == "stop":
            return f"signer stopped ({rec.get('reason')}), spent {rec.get('spent_usd')} USD"
        elif event == "refused" and rec.get("refused") in SIGNER_STOP_REFUSALS:
            return f"signer refused a call: {rec['refused']}, budget left {rec.get('budget_left_usd')} USD"
        return None

    def loop(self) -> None:
        while not self.stop.wait(SIGNER_POLL_S):
            try:
                reason = self.check()
            except Exception as exc:  # noqa: BLE001 - #14192: unwatched, a signer stop would go unseen
                self.at = None
                reason = f"the signer log can no longer be read ({type(exc).__name__}: {exc})"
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
