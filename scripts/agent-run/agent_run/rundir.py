"""One folder per run on the caller's machine, shared by separate processes (#14589).

Why: status, stop and result are new processes, so all state is on disk; a reader never sees half a file.
What: `run.json` (written once by start), `state.json` (the keeper's), `stop` (a request), `result.json`, `patch.diff`
and `agent.log`. The keeper holds `lock` for its whole life, so a free lock means that no keeper lives.
Test: `tests.test_flow`.
"""

from __future__ import annotations

import datetime
import fcntl
import json
import os
import re
import secrets
from pathlib import Path
from typing import TypedDict

RUN_ID = re.compile(r"r[0-9]{8}-[0-9]{6}-[0-9a-f]{8}")


class Run(TypedDict):
    run_id: str
    place: str
    agent: str
    model: str
    repo: str
    sha: str
    model_socket: str
    agent_exe: str          # path on the node, or ""
    agent_file: str         # path here to upload, or ""
    wall_s: float
    silence_s: float
    keep_s: float
    cpus: float
    mem: str
    box_limit: int
    patch_limit: int
    disk_free: int


class State(TypedDict):
    phase: str              # setup, running, ending
    launched: bool          # the node's supervisor was started
    setup_s: float | None
    ssh_pid: int | None
    error: str


def runs_root() -> Path:
    return Path(os.environ.get("AGENT_RUNS_DIR") or os.path.expanduser("~/.local/share/agent-run/runs"))


def new_run_id() -> str:
    return f"r{datetime.datetime.now(datetime.timezone.utc):%Y%m%d-%H%M%S}-{secrets.token_hex(4)}"


class RunDir:
    def __init__(self, run_id: str) -> None:
        if not RUN_ID.fullmatch(run_id):
            raise ValueError(f"not a run id: {run_id!r}")
        self.run_id = run_id
        self.path = runs_root() / run_id

    def write(self, name: str, data: bytes) -> Path:
        """Replace the file in one step. The caller holds the lock, or is the only writer of this name."""
        part = self.path / f".{name}.part"
        part.write_bytes(data)
        os.replace(part, self.path / name)
        return self.path / name

    def write_json(self, name: str, value: object) -> None:
        self.write(name, (json.dumps(value, indent=2, sort_keys=True, allow_nan=False) + "\n").encode())

    def run(self) -> Run:
        run: Run = json.loads((self.path / "run.json").read_bytes())
        return run

    def state(self) -> State:
        try:
            state: State = json.loads((self.path / "state.json").read_bytes())
            return state
        except FileNotFoundError:
            return {"phase": "setup", "launched": False, "setup_s": None, "ssh_pid": None, "error": ""}

    def beat(self) -> None:
        """Note, as the lock's time stamp, that the node was in reach just now."""
        os.utime(self.path / "lock")

    def last_beat(self) -> float:
        return (self.path / "lock").stat().st_mtime

    def lock(self) -> int | None:
        """An fd that holds the run's lock; None while a keeper or another verb has it."""
        fd = os.open(self.path / "lock", os.O_RDWR | os.O_CREAT, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            os.close(fd)
            return None
        return fd
