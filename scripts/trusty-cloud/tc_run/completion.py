"""The end of a run whose work is done, with no operator action (#14187).

Why: a run whose last task had ended kept its node and its signer link until the deadline.
What: once no task runs, the run waits `follow_up_wait_s` for the operator. Each request (`send`, `follow-up`,
`cancel`, `finalize`) starts that wait again when it ends; the run deadline bounds all of it. Then `due` closes the
run to further requests, and `finish_run` cuts the model link, finalizes (patch, test step, metrics), and ends the run
through `stops.end_run` with the cause `completion`. One lock decides between a request and the claim, so a request is
either served before the run ends, or refused. A stop, the deadline or a dead node still ends a claimed run: the gate
cuts the test step, and that stop is the recorded cause.
While the patch cannot be saved, the node holds the only copy, so nothing is removed: `save_patch` tries again until it
is saved, or a stop or the deadline comes. One try may take all the time until the deadline's stop (#14472,
`stops.save_limit_s`); it holds no lock, and every stop cuts it.
A signer that ends while no task runs (`signer_ended`) does not fail the run: the link is cut, a request that needs a
model call is refused, and the run completes as usual.
Test: `tests.test_completion`.
"""
# #14187: completion.

from __future__ import annotations

import contextlib
import threading
import time
from typing import TYPE_CHECKING, Iterator

from . import ops, recovery, stops
from .gate import RunEnding
from .nodes import driver_lead_s
from .rundir import now_iso

if TYPE_CHECKING:
    from .agent import Agent

DEFAULT_WAIT_S = 60.0
MAX_WAIT_S = 600.0
PATCH_RETRY_S = 15.0
MS = len("2026-12-26T00:00:00.000")         # the signer writes `+00:00`, tc-run `Z`
MODEL_OPS = ("send", "follow_up")


class Completion:
    """Whether the run is done, and its end."""

    def __init__(self, agent: "Agent") -> None:
        self.agent = agent
        self.wait_s = float(agent.state.get("follow_up_wait_s", DEFAULT_WAIT_S))
        self.lock = threading.Lock()            # held for a moment only, so a refusal never waits for the test step
        self.requests = 0
        self.idle_since: float | None = None
        self.claimed = False
        self.follow_ups = 0                     # being started: they count as a running task
        self.signer_gone: str | None = None     # why no model call is possible any more
        self.patch_saved = False                # by the automatic end; nothing changes the work tree after that
        self.unsaved: str | None = None         # why the patch is not saved yet

    @property
    def link_done(self) -> bool:
        """The run cuts its link itself, or has done so: the end of the tunnel or the forwarder is no failure."""
        return self.claimed or self.signer_gone is not None

    @contextlib.contextmanager
    def request(self, op: str = "") -> Iterator[None]:
        """Serve one operator request: the run does not complete during it, and waits again after it."""
        with self.lock:
            if self.claimed:
                raise RunEnding(self.held() or
                                "the run is complete and is ending by itself; it takes no further request")
            if self.signer_gone and op in MODEL_OPS:
                raise RunEnding(f"{self.signer_gone}, so no model call is possible: the run takes no further text or "
                                "task, and ends by itself")
            self.requests += 1
            self.follow_ups += op == "follow_up"
        try:
            yield
        finally:
            with self.lock:
                self.requests -= 1
                self.follow_ups -= op == "follow_up"
                self.idle_since = None

    def due(self) -> bool:
        """Claim the run's end when it has been idle for `wait_s`. The agent's main loop asks once per second."""
        with self.lock:
            tasks = self.agent.state["tasks"]
            if self.requests or self.agent.ending or not tasks or any(t["status"] == "running" for t in tasks):
                self.idle_since = None
                return False
            now = time.monotonic()
            self.idle_since = now if self.idle_since is None else self.idle_since
            self.claimed = now - self.idle_since >= self.wait_s
            return self.claimed

    def signer_ended(self, reason: str, at: str | None) -> None:
        """The signer ended, or signs nothing more. `at`: when (ISO, UTC), or None when that is now.

        It fails the run only when a task ran at that time: a refusal can be read after the task it failed has ended.
        """
        with self.lock:
            if self.claimed:
                return
            last = (self.agent.state["tasks"] or [{"status": "running"}])[-1]       # no task yet: the run needs it
            idle = last["status"] != "running" and not self.follow_ups and \
                (at is None or at[:MS] >= (last.get("seen") or last["ended"] or "")[:MS])
            if idle:
                self.signer_gone = reason
        if not idle:
            return self.agent.auto_stop("signer", reason)
        self.agent.log(f"no task runs, so the run goes on to its end without model calls: {reason}")
        # Nobody watches the signer's port from here, and another signer could take it.
        self.agent.attempt("cut the model link", self.agent.end_link)

    def finish_run(self) -> None:
        """Save the patch, test it, remove everything. Only a patch that is not saved keeps the run up."""
        agent = self.agent
        status = agent.state["tasks"][-1]["status"]
        agent.attempt("cut the model link", agent.end_link)     # the test step can be slow; the gate stays open for it
        while not self.save_patch():
            if agent.stop.wait(PATCH_RETRY_S) or agent.ending:
                return                          # a stop or the deadline ends the run, after one more try
        try:
            self.finalize()
        except RunEnding:
            return                              # a stop came first: it cut this step, and it ends the run
        except Exception as exc:  # noqa: BLE001 - the run must still end
            self.note(f"finalize failed: {type(exc).__name__}: {exc}")
        stops.end_run(agent, "completion", f"the last task ended ({status}) and nothing came for {self.wait_s:g} s"
                      + (f"; {self.signer_gone}" if self.signer_gone else ""))
        agent.stop.set()

    def save_patch(self) -> bool:
        """Whether the patch is on this host's disk now."""
        why, first = "", self.unsaved is None
        # #14472: before the try, as it can be slow: `status` says so, and so does a stop that cuts it and saves nothing.
        self.unsaved = self.unsaved or f"the save that began at {now_iso()} has not ended"
        try:
            self.patch_saved = stops.save_patch(self.agent, strict=True)
        except RunEnding:
            return False                        # the stop makes the last try
        except Exception as exc:  # noqa: BLE001 - e.g. a full disk here
            why = recovery.reason(exc)
        if not self.patch_saved and first:
            self.agent.log(f"the run is not ended: the patch is not saved: {why}")
        self.unsaved = None if self.patch_saved else why
        return self.patch_saved

    def held(self) -> str | None:
        """What `status` says while the patch is not saved."""
        if (why := self.unsaved) is None:
            return None
        state = self.agent.state
        left = max(0, ops.remaining_s(state) - driver_lead_s(state)) // 60
        return (f"NOT SAVED ({why}). The last task has ended and the model link is cut; container "
                f"{state['container']} on node {state['node']} has the only copy. A slow save may go on until the "
                "deadline. After one that failed, remove the cause (there, or free disk space here): the agent tries again "
                f"every {PATCH_RETRY_S:g} s and then ends the run. At the deadline, in {left} min, and at "
                "`tc-run stop` it tries once more and removes the container in any case; a run whose patch is then not saved "
                "is failed, with only the last copy (recovered.diff) left")

    def finalize(self) -> None:
        agent = self.agent
        with agent.lock:
            ops.finalize(agent.state, agent.rd, agent.node, agent.pipe, patch_kept=True)
            if (agent.state.get("test_run") or {}).get("exit_code") is None:
                self.note("the test step gave no exit code; see test.log. Until the run's deadline `tc-run finalize` runs the test "
                          "again; after it, test patch.diff by hand (README.md, 'Test a saved patch by hand')")
            agent.save()

    def note(self, problem: str) -> None:
        self.agent.stop_errors.append(problem[:400])
        self.agent.log(problem)
