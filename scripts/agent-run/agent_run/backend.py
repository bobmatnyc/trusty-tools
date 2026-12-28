"""What a place must offer to run an agent (#14589). `direct.py` is the only one so far.

Test: `tests.test_flow`.
"""

from __future__ import annotations

import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import IO, Literal, Protocol


class BackendError(Exception):
    """The place could not be reached or refused a command."""


@dataclass(frozen=True)
class Fetched:
    """`absent`: no folder there. `running`: ask again. `done`: `files` names the saved work, stored here."""

    state: Literal["absent", "running", "done"]
    files: dict[str, Path]


class Backend(Protocol):
    def check(self) -> None:
        """Raise `BackendError` if the place is not configured. Opens no connection."""

    def prepare(self, run_id: str, bundle: IO[bytes]) -> None:
        """Make the run folder there from a tar."""

    def run(self, run_id: str, model_socket: str) -> subprocess.Popen[bytes]:
        """Start the agent. stdin: any byte is a heartbeat, the word `stop` stops, end of file ends the run.
        stdout: JSON lines `{"event": "started"}` and `{"event": "done"}`. The model link lives as long as this."""

    def fetch(self, run_id: str, into: Path, limit: int) -> Fetched:
        """Store the saved work in the folder `into`; more than `limit` bytes is an error."""

    def remove(self, run_id: str) -> None:
        """End and delete whatever is left of the run."""

    def look(self, run_id: str) -> list[str]:
        """What of the run is still there. Raises `BackendError` when that cannot be seen."""
