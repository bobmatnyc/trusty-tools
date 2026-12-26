"""The end of a run whose work is done, with no operator action (#14187).

Why: a run whose last task had ended kept its node and its signer link until the deadline.
What: once no task runs, the run waits `follow_up_wait_s` for the operator. Each request (`send`, `follow-up`,
`cancel`, `finalize`) starts that wait again when it ends; the run deadline bounds all of it. Then `due` closes the
run to further requests, and `finish_run` cuts the model link, finalizes (patch, test step, metrics), and ends the run
through `stops.end_run` with the cause `completion`. One lock decides between a request and the claim, so a request is
either served before the run ends, or refused. A stop, the deadline or a dead node still ends a claimed run: the gate
cuts the test step, and that stop is the recorded cause.
Test: `tests.test_completion`.
"""
# #14187: completion.

from __future__ import annotations

import contextlib
import threading
import time
from typing import TYPE_CHECKING, Iterator

from . import ops, stops
from .gate import RunEnding

if TYPE_CHECKING:
    from .agent import Agent

DEFAULT_WAIT_S = 60.0
MAX_WAIT_S = 600.0


class Completion:
    """Whether the run is done, and its end."""

    def __init__(self, agent: "Agent") -> None:
        self.agent = agent
        self.wait_s = float(agent.state.get("follow_up_wait_s", DEFAULT_WAIT_S))
        self.lock = threading.Lock()            # held for a moment only, so a refusal never waits for the test step
        self.requests = 0
        self.idle_since: float | None = None
        self.claimed = False

    @contextlib.contextmanager
    def request(self) -> Iterator[None]:
        """Serve one operator request: the run does not complete during it, and waits again after it."""
        with self.lock:
            if self.claimed:
                raise RunEnding("the run is complete and is ending by itself; it takes no further request")
            self.requests += 1
        try:
            yield
        finally:
            with self.lock:
                self.requests -= 1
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

    def finish_run(self) -> None:
        """Save the patch, test it, remove everything. A failed step is recorded and never keeps the run up."""
        agent = self.agent
        status = agent.state["tasks"][-1]["status"]
        agent.attempt("cut the model link", agent.end_link)     # the test step can be slow; the gate stays open for it
        try:
            self.finalize()
        except RunEnding:
            return                              # a stop came first: it cut this step, and it ends the run
        except Exception as exc:  # noqa: BLE001 - the run must still end
            self.note(f"finalize failed: {type(exc).__name__}: {exc}")
        stops.end_run(agent, "completion", f"the last task ended ({status}) and nothing came for {self.wait_s:g} s")
        agent.stop.set()

    def finalize(self) -> None:
        agent = self.agent
        with agent.lock:
            ops.finalize(agent.state, agent.rd, agent.node, agent.pipe)
            if (agent.state.get("patch") or {}).get("bytes") is None:
                agent.state["finalized_at"] = None      # the stop tries the patch again; `tc-run finalize` can test it
                self.note(f"finalize saved no patch: {(agent.state.get('patch') or {}).get('error')}")
            elif (agent.state.get("test_run") or {}).get("exit_code") is None:
                self.note("the test step gave no exit code; see test.log")
            agent.save()

    def note(self, problem: str) -> None:
        self.agent.stop_errors.append(problem[:400])
        self.agent.log(problem)
