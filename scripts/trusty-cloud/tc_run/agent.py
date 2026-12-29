"""The per-run background process that holds the node's stdio pipe (#14140).

Why: `tcode serve --stdio` is one long-lived connection, so one process must own it for the run's whole life while
short-lived verbs come and go.
What: `Agent.main` listens on `ctl.sock`, starts the node, waits for `ping`, checks the repo out, runs the first `task.run`
(micro coder, PM and coder model pinned) and `session.attach`es. Every `session.event` notification is appended to
`events.jsonl` once, by rising `seq`. A thread samples the container every 5 s; another enforces the deadline, also during boot: `driver_lead_s` before `deadline_s`
it cancels the session, saves the patch and removes the container; the container's own `timeout` (start.sh) ends it at
`deadline_s` regardless. The main loop rewrites `metrics.json` every 5 min. If the pipe drops without a shutdown, `node_status` becomes `failed` with the reason.
Live on the node it also opens the signer link first (the Studio-side `ssh -R` tunnel, which it starts and watches by
pid) and starts the forwarder sidecar once the coding container answers. Every process starts through the node's
`gate.Gate`. A run whose work is done ends itself (`completion`). Every stop, automatic or
`tc-run stop`, goes through `stops.end_run`, then `finish` on the main thread; #14192: so does a signal to the agent, a
`task.run` whose reply does not come within `TASK_REPLY_LIMIT_S` or does not confirm the micro coder, and an error on the
thread that reads or records events (`lose_events`).
Stdio is the transport here, so the live stream is `session.attach`'s notifications, not the socket-only
`session.events`; resume-by-seq is served from `events.jsonl` by `tc-run watch`.
Test: `tests.test_flow.FlowTest.test_full_rehearsal_flow`, `tests.test_flow.FlowTest.test_pipe_drop_marks_node_failed`,
`tests.test_stops`, `tests.test_no_reply`, `tests.test_event_loss`, `tests.test_stop_paths`.
"""
# #14140: background run agent.

from __future__ import annotations

import json
import os
import queue
import signal
import socket
import threading
import time
import traceback
from typing import Any, Callable

from . import ctl, metrics, ops, records, recovery, signer_end, stops
from .completion import Completion
from .gate import LINKS, Gate, RunEnding
from .guard import CODER_MODE, mode_problem
from .nodes import NodeError, driver_lead_s, make_node
from .rpc import NoReply, RpcError, RpcPipe
from .rundir import RunDir, now_iso

SAMPLE_EVERY_S = 5.0
METRICS_EVERY_S = 300.0
TASK_REPLY_LIMIT_S = 60.0
FINISH_WAIT_S = 5.0          # per wait in `finish`; all of them stay below the 30 s a verb waits for the agent


class Agent:
    """One run's agent. All state changes go through `self.lock`."""

    def __init__(self, run_dir: RunDir) -> None:
        self.rd = run_dir
        self.state = run_dir.load()
        self.node = make_node(self.state, run_dir)
        self.lock = threading.RLock()
        self.pipe: RpcPipe | None = None
        self.expect_exit = False
        self.ending = False                     # set first by stops.end_run
        self.cause: Any = None                  # the first `end_run`'s (by, reason, on_cut)
        self.booted = False
        self.completion = Completion(self)
        self.end_lock = threading.RLock()       # held by stops.end_run; never taken while holding `self.lock`
        self.stop_errors: list[str] = []        # what failed during the stop; `state["stop"]["errors"]`
        self.workers: list[threading.Thread] = []       # threads that may use the node; `finish` waits for them
        self.task_reply_limit_s = TASK_REPLY_LIMIT_S
        self.forwarder_start: dict[str, Any] = {}
        self.stop = threading.Event()
        # Events reach a queue, so the pipe reader never waits on `self.lock`;
        # the worker starts after the attach replay, so seq order holds.
        self.events_q: queue.Queue[dict[str, Any] | None] = queue.Queue()
        self.attached = threading.Event()
        self.replay: list[dict[str, Any]] = []
        events = run_dir.read_events()
        self.events_thread = threading.Thread(target=self.event_loop, name="events", daemon=True)
        self.max_seq = max((int(e["seq"]) for e in events), default=0)       # tcode's first `seq` is 1
        self.lost: str | None = None            # why `records` can no longer become `complete`
        self.drained = False                    # every event of the pipe is recorded

    # -- processes: the gate keeps them ----------------------------------------
    @property
    def gate(self) -> Gate:
        return self.node.gate

    @property
    def tunnel(self) -> Any:
        """The Studio-side ssh -R, started here and watched by pid."""
        return self.gate.procs.get("tunnel")

    @tunnel.setter
    def tunnel(self, proc: Any) -> None:
        self.gate.procs["tunnel"] = proc

    @property
    def forwarder(self) -> Any:
        """The ssh that holds the forwarder sidecar's docker run."""
        return self.gate.procs.get("forwarder")

    def work(self, target: Callable[..., None], *args: Any) -> None:
        """Run `target` on a thread that `finish` waits for."""
        thread = threading.Thread(target=target, args=args, daemon=True)
        thread.start()
        self.workers.append(thread)

    # -- state ---------------------------------------------------------------
    def save(self) -> None:
        with self.lock:
            self.rd.save(self.state)

    def log(self, msg: str) -> None:
        try:
            print(f"{now_iso()} {msg}", flush=True)
        except OSError:
            pass                                # #14192: agent.log is on the full disk too

    def attempt(self, what: str, step: Callable[[], Any], default: Any = None) -> Any:
        """#14192: one step of a stop: a failure goes to the stop record and the log, never to the caller.

        Test: `tests.test_no_reply.DiskFailureTest`.
        """
        try:
            return step()
        except Exception as exc:  # noqa: BLE001 - the later steps of the stop must still run
            self.stop_errors.append(f"{what} failed: {type(exc).__name__}: {exc}"[:400])
            self.log(self.stop_errors[-1])
            return default

    def write_metrics(self, transcript: dict[str, Any] | None = None) -> str | None:
        """Write both metrics files; the problem when they could not be written, else `None`."""
        with self.lock:
            try:
                metrics.write(self.rd, self.state, self.rd.read_events(),
                              transcript or ops.load_transcript(self.rd))
            except Exception as exc:  # noqa: BLE001 - #14192: an odd event must not end a stop or the deadline loop
                self.log(f"metrics not written: {exc}")
                return f"{type(exc).__name__}: {exc}"
        return None

    def fail_node(self, reason: str) -> None:
        with self.lock:
            self.state["node_status"] = "failed"
            self.state["node_error"] = reason
            for task in self.state["tasks"]:
                if task["status"] == "running":
                    task["status"], task["ended"] = "failed", now_iso()
            self.save()
        self.log(f"node failed: {reason}")
        self.write_metrics()

    # -- node pipe -----------------------------------------------------------
    def on_event(self, env: dict[str, Any]) -> None:
        """Pipe-reader side: queue the envelope."""
        self.events_q.put(env)

    def event_loop(self) -> None:
        """The event thread: record events until the agent stops; an error ends the run, not just the thread."""
        try:
            self.record_events()
            self.drained = True
        except Exception as exc:  # noqa: BLE001 - #14192: a run nobody records may still be paid for
            self.lose_events(exc)

    def lose_events(self, exc: Exception) -> None:
        """#14192: events can no longer be read or recorded: end the run, and mark its records incomplete.

        The last task is failed even when it had ended: what came after its last recorded event is not known.
        Test: `tests.test_event_loss`.
        """
        problem = f"events can no longer be recorded ({type(exc).__name__}: {exc}), so the run was ended"
        late, self.lost = self.ending, problem          # no lock: a slow step may hold it, and calls go on
        self.state["records"] = {"format": records.FORMAT, "state": "incomplete", "why": problem}
        if late:                                # the stop goes on without them; it may have written its files already
            with self.lock:
                self.stop_errors.append(problem[:400])
                self.log(problem)
                self.write_metrics()
                self.attempt("save run.json", self.save)
            return
        self.end_failed("events", problem, self.state["tasks"][-1] if self.state["tasks"] else {})
        self.stop.set()

    def record_events(self) -> None:
        """Apply the attach replay and the queued live events in seq order, until `finish` queues `None`."""
        self.attached.wait()
        first: list[Any] = list(self.replay)
        while not self.events_q.empty():
            first.append(self.events_q.get_nowait())
        for env in sorted((e for e in first if e is not None), key=lambda e: int(e.get("seq", -1))):
            self.apply_event(env)
        while None not in first:
            first = [self.events_q.get()]
            if first[0] is not None:
                self.apply_event(first[0])

    def apply_event(self, env: dict[str, Any]) -> None:
        """Append one envelope by rising seq; close a task on `session_done`."""
        with self.lock:
            seq = int(env["seq"])
            if seq <= self.max_seq:
                return
            if seq != self.max_seq + 1:         # #14192: tcode's are gap-free; it skips events for a slow reader
                self.lost = self.lost or f"the events between seq {self.max_seq} and {seq} never came"
            self.max_seq = seq
            with open(self.rd.events, "a") as handle:
                handle.write(json.dumps(env, sort_keys=True) + "\n")
            if env.get("kind") != "session_done":
                return
            status = (env.get("event") or {}).get("status", "failed")
            ended = next((t for t in self.state["tasks"] if not (t.get("done_seq") or t.get("refused"))), None)
            if ended is not None:               # tcode runs one task at a time
                ended["done_seq"] = seq
            for task in self.state["tasks"]:
                if task["status"] == "running":
                    task["ended_as"] = status                # #14192: tcode's own word for the cause
                    task["ended"], task["seen"] = env.get("at") or now_iso(), now_iso()      # the node's clock, ours
                    task["status"] = metrics.SESSION_TO_WORK.get(status, "failed")      # last: `signer_ended` reads both
            self.save()
        self.work(self._after_task)

    def _after_task(self) -> None:
        self.write_metrics(ops.fetch_transcript(self.pipe, self.state, self.rd))

    def on_eof(self, rc: int | None) -> None:
        if self.expect_exit:
            return
        tail = self.rd.stderr_tail()
        self.auto_stop("node", f"node pipe closed (exit {rc}){': ' + tail if tail else ''}")

    # -- stops ---------------------------------------------------------------
    def auto_stop(self, by: str, reason: str) -> None:
        """A stop the driver detected itself: end the run, then let the agent exit."""
        try:
            stops.end_run(self, by, reason)
        finally:
            self.stop.set()

    def on_child_exit(self, name: str, code: int) -> None:
        if self.ending or self.expect_exit or self.completion.link_done:
            return
        what = {4: " (tunnel down)", 5: " (idle timeout: a silent call was cut)"}.get(code, "") \
            if name == "forwarder" else ""
        pid = (self.tunnel if name == "tunnel" else self.forwarder).pid
        self.auto_stop(name, f"{name} ssh (pid {pid}) exited with code {code}{what}")

    def watch_signer(self) -> None:
        """The signer (same host, its JSON log) stops, refuses on budget/deadline, or dies: the end of a running task."""
        if self.state.get("signer_log"):
            watch = stops.SignerWatch(self.state["signer_log"], lambda r: self.completion.signer_ended(r, watch.at),
                                      self.stop, expect_fake=self.state.get("upstream") == "fake")
            watch.start()

    def open_link(self) -> None:
        """Clear this run's stale socket, start the tunnel, wait for the bind, watch the tunnel by pid."""
        self.node.prepare_link()
        self.gate.spawn("tunnel", self.node.spawn_tunnel)
        with self.lock:
            self.state["tunnel_pid"] = self.tunnel.pid
            self.save()
        self.node.wait_socket(self.tunnel)
        stops.watch_process("tunnel", self.tunnel, self.on_child_exit)

    def start_forwarder(self) -> None:
        """The sidecar joins the coding container's network namespace, so the container must be up."""
        self.gate.spawn("forwarder", self.node.spawn_forwarder)
        first = stops.wait_line(self.forwarder, 120)
        if not first or first.get("event") != "start":
            raise NodeError(f"the forwarder sidecar did not start: {first}")
        self.forwarder_start = first
        stops.copy_lines(self.forwarder, str(self.rd.path / "forwarder.log"))
        stops.watch_process("forwarder", self.forwarder, self.on_child_exit)

    def end_link(self) -> None:
        """End the tunnel and forwarder ssh this agent started (by their Popen)."""
        self.gate.end(*LINKS)

    def boot(self) -> None:
        """Start the node, check out, run the first task, attach."""
        with self.lock:
            ops.prepare_source(self.state, self.rd, self.gate)
            self.save()
        if self.node.has_link():
            self.open_link()
        proc = self.gate.spawn("serve", self.node.spawn_serve)
        self.pipe = RpcPipe(proc, self.on_event, self.on_eof, self.lose_events)
        self.pipe.call("ping", {}, timeout=300)
        if self.node.has_link():
            self.start_forwarder()
        with self.lock:
            if self.ending:                     # #14192: the stop has recorded, or will record, the node's status
                raise RunEnding("the run is ending")
            self.state["node_status"] = "active"
            self.save()
        with self.lock:
            ops.checkout(self.state, self.rd, self.node)
            self.save()
        self.start_task(self.state["task"])
        self.write_metrics()
        with self.lock:
            if self.ending:
                raise RunEnding("the run is ending")
            self.state["boot_done"] = True      # `start` waits for it: a session id alone does not say the run lives
            self.save()

    def task_params(self, text: str) -> dict[str, Any]:
        model = self.state["pm_model"]
        params: dict[str, Any] = {
            "task_description": text, "project": self.node.workdir, "coder_mode": CODER_MODE,
            "pm_model": model, "model_override": model, "deadline_secs": ops.remaining_s(self.state),
        }
        if self.state.get("pm_max_turns"):                      # #14192: the PM's turns only, not a worker's
            params["max_turns"] = self.state["pm_max_turns"]
        if self.state.get("session_id"):
            params["session_id"] = self.state["session_id"]
        return params

    def start_task(self, text: str) -> dict[str, Any]:
        """`task.run`: the first task mints the session, a follow-up reuses it.

        No reply, or one that does not confirm the micro coder, ends the run (#14192). A JSON-RPC error does not: tcode
        refused the task before starting it. A closed pipe ends it in `on_eof`.
        """
        assert self.pipe is not None
        with self.lock:
            if self.ending:
                raise RpcError("the run is ending; no further task starts")
            task = {"text": text, "started": now_iso(), "ended": None, "status": "running"}
            self.state["tasks"].append(task)
            self.state["finalized_at"] = None
            try:
                self.save()
            except OSError:                     # #14192: nothing was sent, so nothing runs
                task.update(status="failed", ended=now_iso(), refused=True)
                raise
        try:
            result = self.pipe.call("task.run", self.task_params(text), timeout=self.task_reply_limit_s)
        except RpcError as exc:
            if isinstance(exc, NoReply) and not self.ending:
                problem = f"{exc}; the task may have started unseen, so the run was ended"
                self.end_failed("no-reply", problem, task)
                raise RpcError(problem) from exc
            with self.lock:
                task.update(status="failed", ended=now_iso())
                task.pop("ended_as", None)      # the node may have finished it, then died before its reply
                if exc.code is not None:        # a JSON-RPC error: tcode never started it
                    task["refused"] = True
                self.attempt("save run.json", self.save)
            self.write_metrics()                # the stop may have written its own before this
            raise
        if problem := mode_problem(result):     # #14479: also while another stop runs, so that the record has it
            self.end_failed("mode-check", problem, task, (result or {}).get("session_id"))
            raise RpcError(problem)
        if self.ending:
            raise RpcError("the run ended before the reply to task.run came")
        if not self.state.get("session_id"):
            with self.lock:
                self.state["session_id"] = result["session_id"]
                self.save()
            replay = self.pipe.call("session.attach", {"session_id": result["session_id"]})
            self.replay = list(replay.get("events") or [])
            self.attached.set()
        return result

    def end_failed(self, by: str, problem: str, task: dict[str, Any], session_id: str | None = None) -> None:
        """#14192: end the run, and record the failure as soon as the link is cut: the task may be paid for."""
        def record() -> None:
            with self.lock:
                self.state["session_id"] = self.state.get("session_id") or session_id       # the stop cancels it
                task.update(status="failed", ended=now_iso())            # also when `session_done` came first
                task.pop("ended_as", None)
                self.fail_node(problem)

        if stops.end_run(self, by, problem, on_cut=record)["by"] != by:
            with self.lock:                     # #14479: another stop came first and stays the cause; this was found too
                task.update(status="failed", ended=task.get("ended") or now_iso())      # tcode: `cancelled`, by the stop
                self.completion.note(problem)
                self.write_metrics()
                self.attempt("save run.json", self.save)

    # -- control socket ------------------------------------------------------
    def handle(self, req: dict[str, Any]) -> dict[str, Any]:
        op = req.get("op")
        if op == "ping":
            return {"ok": True, "patch_held": self.completion.held()}
        if op == "shutdown":
            stops.end_run(self, "operator", "tc-run teardown")      # #14192: a run already ended keeps its record
            self.stop.set()
            return {"ok": True}
        if op == "stop":
            return {"ok": True, "result": stops.end_run(self, "operator", "tc-run stop")}
        with self.completion.request(op):
            return self.serve_request(op, req)

    def serve_request(self, op: Any, req: dict[str, Any]) -> dict[str, Any]:
        """The ops that a completed run no longer takes."""
        if op == "finalize":
            with self.lock:
                msg = ops.finalize(self.state, self.rd, self.node, self.pipe)
                self.save()
            return {"ok": True, "message": msg}
        if self.pipe is None or self.pipe.closed:
            return {"ok": False, "error": f"node is not connected ({self.state.get('node_error') or 'booting'})"}
        sid = self.state.get("session_id")
        if not sid:
            return {"ok": False, "error": "no session yet"}
        if op == "send":
            return {"ok": True, "result": self.pipe.call("session.send", {"session_id": sid, "input": req["text"]})}
        if op == "cancel":
            return {"ok": True, "result": self.pipe.call("session.cancel", {"session_id": sid}, timeout=120)}
        if op == "follow_up":
            return {"ok": True, "result": self.start_task(req["text"])}
        return {"ok": False, "error": f"unknown op {op!r}"}

    def serve_conn(self, conn: socket.socket) -> None:
        with conn:
            try:
                req = json.loads(ctl.read_line(conn) or b"{}")
                answer = self.handle(req)
            except (RpcError, NodeError, KeyError, ValueError, OSError, RunEnding) as exc:
                answer = {"ok": False, "error": str(exc)}
            try:
                conn.sendall(json.dumps(answer).encode() + b"\n")
            except OSError:
                pass
        if self.state.get("stop"):
            self.stop.set()                    # after the answer, so `tc-run stop` reads it

    def serve_ctl(self, sock: socket.socket) -> None:
        while not self.stop.is_set():
            try:
                conn, _ = sock.accept()
            except OSError:
                return
            self.work(self.serve_conn, conn)

    # -- lifecycle -----------------------------------------------------------
    def finish(self) -> None:
        """#14192: the agent's last steps, on the main thread, after the stop and boot have ended.

        End the signer and tcode's pipe, record what it still sent, wait for the workers. The stop listed the containers while a
        command it cut, or a worker, may still have been making one: then remove and list again.
        Test: `tests.test_stop_paths.BootStopTest`.
        """
        self.gate.close()                       # closed already; from here this thread may use the node
        # #14626: the work is saved and the node is clean, so the signer is of no more use. On a thread: it may take 15 s,
        # and a verb waits 30 s for this agent.
        signer = threading.Thread(target=self.attempt, daemon=True,
                                  args=("end the signer", lambda: signer_end.end(self.state, "tc-run agent")))
        signer.start()
        if self.pipe is not None:
            self.pipe.end(FINISH_WAIT_S)
        self.gate.end("serve")
        self.events_q.put(None)
        self.attached.set()
        limit = time.monotonic() + 2 * FINISH_WAIT_S        # a client whose request ended the run gets its answer
        self.events_thread.join(2 * FINISH_WAIT_S)          # first: it starts a worker at each task's end
        workers = list(self.workers)                        # a later one is a client, and `ending` refuses it
        for thread in workers:
            thread.join(max(0.0, limit - time.monotonic()))
        busy = any(t.is_alive() for t in workers)
        proved = (self.state.get("cleanup") or {}).get("result") != "unproven"      # else the node does not answer
        if proved and (busy or self.gate.killed or not self.booted):
            self.attempt("remove the containers again", lambda: stops.settle(self, *stops.remove_all(self)))
        signer.join()                           # bounded by itself; the last save has its end and its final account
        self.seal(busy)

    def seal(self, busy: bool) -> None:
        """#14192: the only place that says `complete`. When this save fails, the disk still says `open`, which reads
        as incomplete once the agent is gone.

        Test: `tests.test_record_seal`.
        """
        why = self.lost
        if self.pipe is not None and (not self.pipe.ended() or self.pipe.garbled):
            why = why or "not every line the node sent was read"
        if busy or not self.drained:
            why = why or "a thread that records was still busy when the agent ended"
        if not all(t.get("done_seq") or t.get("refused") for t in self.state["tasks"]):
            why = why or "a task's own end never came"
        with self.lock:
            self.state["records"] = {"format": records.FORMAT, "state": "incomplete" if why else "complete",
                                     **({"why": why} if why else {})}
            stops.write_figures(self)
            self.attempt("save run.json at the agent's end", self.save)

    def sample_loop(self) -> None:
        while not self.stop.wait(SAMPLE_EVERY_S):
            if self.state.get("node_status") != "active":
                continue
            try:
                sample = self.node.sample()
            except RunEnding:
                return
            except (NodeError, OSError) as exc:
                self.log(f"sample failed: {exc}")
                continue
            if not sample:
                continue
            with self.lock:
                stats = self.state.setdefault("stats", {"samples": 0})
                stats["samples"] = stats.get("samples", 0) + 1
                for src, dst in (("cpu_pct", "peak_cpu_pct"), ("mem_bytes", "peak_mem_bytes"),
                                 ("mem_limit_bytes", "mem_limit_bytes"), ("nr_throttled", "nr_throttled"),
                                 ("throttled_usec", "throttled_usec"), ("nr_periods", "nr_periods"),
                                 ("memory_peak", "memory_peak")):
                    if src in sample:
                        stats[dst] = max(sample[src], stats.get(dst) or 0)
                self.save()

    def watch_deadline(self) -> None:
        """#14140: before the container's own limit. #14192: a thread, so boot is under the deadline too."""
        while not self.stop.wait(0.5):
            if ops.remaining_s(self.state) <= max(1, driver_lead_s(self.state)):
                self.enforce_deadline()
                return

    def on_signal(self, number: int, _frame: Any) -> None:
        """On a thread: the interrupted code may hold a lock the stop needs."""
        name = signal.Signals(number).name
        threading.Thread(target=lambda: self.auto_stop("signal", f"the agent got {name}"), daemon=True).start()

    def enforce_deadline(self) -> None:
        self.auto_stop("deadline", f"deadline of {self.state['deadline_s']} s reached")

    def main(self) -> int:
        """Run until a stop, holding the run directory's lock, which tells other verbs this agent lives."""
        lock = records.hold(self.rd, None)
        try:
            return 0 if (self.rd.path / records.NO_START).exists() else self._main()
        finally:
            if lock is not None:
                os.close(lock)

    def _main(self) -> int:
        sock = ctl.listen(self.rd.ctl_sock)
        with self.lock:
            self.state["agent_pid"], self.state["agent_lock"] = os.getpid(), True
            self.state["compute_usd"] = self.node.compute_usd()
            self.save()
        threading.Thread(target=self.serve_ctl, args=(sock,), daemon=True).start()
        self.work(self.sample_loop)
        self.work(recovery.Copier(self).loop)
        self.events_thread.start()
        threading.Thread(target=self.watch_deadline, daemon=True).start()
        self.watch_signer()
        try:
            self.boot()
            self.booted = True
        except Exception as exc:  # noqa: BLE001 - every boot failure is recorded, and the run is ended
            self.log(traceback.format_exc())
            self.auto_stop("boot", f"boot: {exc}")      # a run already ended keeps its first stop record
        last_write = time.monotonic()
        while not self.stop.wait(1.0):
            if not self.completion.claimed and self.completion.due():
                self.completion.finish_run()
            if time.monotonic() - last_write >= METRICS_EVERY_S and not self.state.get("finalized_at"):
                self.write_metrics()
                last_write = time.monotonic()
        self.finish()
        sock.close()
        if self.rd.ctl_sock.exists():
            self.rd.ctl_sock.unlink()
        return 0


def run(run_dir: str) -> int:
    """Entry point of `tc-run _agent <run-dir>`."""
    agent = Agent(RunDir(run_dir))
    for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(number, agent.on_signal)
    return agent.main()
