"""Run directory layout, `run.json` state and time helpers (#14140).

Why: every verb is a separate process, so the run's state lives on disk in
one directory per run, written atomically so a reader never sees half a file.
What: `RunDir` names the files and loads/saves `run.json`; `now_iso` and
`ms_between` are the one time format (ISO-8601 UTC with ms and `Z`). In
`run.json` a value that is not measured is `None`; only `metrics.json`
spells it `"unknown"`.
Single-writer rule: while the agent process lives, only the agent writes
`run.json`; a CLI verb writes it only after the agent is gone.
Test: `tests.test_flow.FlowTest.test_full_rehearsal_flow`.
"""
# #14140: run directory and state.

from __future__ import annotations

import datetime as _dt
import json
import os
import secrets
import shlex
import tempfile
from pathlib import Path
from typing import Any

DEFAULT_RUNS_DIR = "~/.local/share/trusty-cloud/runs"   # expanded at each call, so `HOME` is read then


def runs_root() -> Path:
    """The parent of every run directory: `$TC_RUNS_DIR`, else `DEFAULT_RUNS_DIR` under the user's home.

    Test: `tests.test_flow.RunsRootTest.test_runs_root_defaults_under_home_and_tc_runs_dir_wins`.
    """
    return Path(os.environ.get("TC_RUNS_DIR") or os.path.expanduser(DEFAULT_RUNS_DIR))


def new_run_id() -> str:
    """A sortable, container-name-safe run id, e.g. `r20261223-213800-a1b2`."""
    stamp = _dt.datetime.now(_dt.timezone.utc).strftime("%Y%m%d-%H%M%S")
    return f"r{stamp}-{secrets.token_hex(2)}"


def now_iso() -> str:
    """Now, as ISO-8601 UTC with milliseconds and a `Z` suffix."""
    now = _dt.datetime.now(_dt.timezone.utc)
    return now.strftime("%Y-%m-%dT%H:%M:%S.") + f"{now.microsecond // 1000:03d}Z"


def parse_iso(text: str) -> _dt.datetime:
    """Parse an ISO-8601 timestamp, `Z` or offset form, any fraction width."""
    text = text.strip().replace("Z", "+00:00")
    if "." in text:
        head, rest = text.split(".", 1)
        frac = rest[: len(rest) - len(rest.lstrip("0123456789"))]
        tz = rest[len(frac):]
        text = f"{head}.{(frac + '000000')[:6]}{tz}"
    return _dt.datetime.fromisoformat(text)


def now_utc() -> _dt.datetime:
    """Now, timezone-aware UTC (one seam for tests)."""
    return _dt.datetime.now(_dt.timezone.utc)


def remaining_s(state: dict[str, Any]) -> int:
    """Seconds left before the run's enforced deadline (`deadline_s` from `times.started`), at least 1."""
    elapsed = (now_utc() - parse_iso(state["times"]["started"])).total_seconds()
    return max(1, int(state["deadline_s"] - elapsed))


def ms_between(start: str | None, end: str | None) -> int | None:
    """Whole milliseconds from `start` to `end`, `None` when either is missing."""
    if not start or not end:
        return None
    delta = parse_iso(end) - parse_iso(start)
    return max(0, int(delta.total_seconds() * 1000))


def write_atomic(path: Path, data: bytes) -> None:
    """Write `data` to a temp file in `path`'s directory, then rename it."""
    fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.")
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
        os.replace(tmp, path)
    except BaseException:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise


def dump_json(value: Any) -> bytes:
    """Stable JSON bytes: sorted keys, two-space indent, trailing newline."""
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode()


def tunnel_text(folder: str, limit_s: int) -> str:
    """#14692: what the node runs for the tunnel: it removes the run's folder when the Mac side of the tunnel is gone.

    `cat` ends when the ssh or its stdin does, or after `limit_s` when the Mac fell silent and nothing closes. The `;` after it
    matters: `timeout` then exits 124. Docker lets go of the folder a little after the forwarder's end: hence the tries. It
    names the two files that tc-run made, and never a container: at a stop the work is still in one. The caller has checked
    `folder` (`nodes.check_dir`), so it holds no quote and no `$`.
    Test: `tests.test_crash_end.TunnelTextTest`.
    """
    return "sh -c " + shlex.quote(
        f'{{ timeout {limit_s} cat; rm -f -- "{folder}/signer.sock"; '
        f'for i in 1 2 3 4 5 6 7 8 9 10; do rm -f -- "{folder}/uds_forward.py"; rmdir -- "{folder}" && break; sleep 1; done; '
        "} >/dev/null 2>&1")


class RunDir:
    """The files of one run, under `<runs-root>/<run-id>/`."""

    def __init__(self, path: Path) -> None:
        self.path = Path(path)

    @classmethod
    def for_id(cls, run_id: str) -> "RunDir":
        """The run directory of `run_id` under the runs root."""
        if not run_id or "/" in run_id or run_id.startswith("."):
            raise ValueError(f"not a run id: {run_id!r}")
        return cls(runs_root() / run_id)

    @property
    def run_json(self) -> Path:
        return self.path / "run.json"

    @property
    def events(self) -> Path:
        return self.path / "events.jsonl"

    @property
    def ctl_sock(self) -> Path:
        return self.path / "ctl.sock"

    @property
    def metrics(self) -> Path:
        return self.path / "metrics.json"

    @property
    def transcript(self) -> Path:
        return self.path / "transcript.json"

    @property
    def patch(self) -> Path:
        return self.path / "patch.diff"

    @property
    def recovered(self) -> Path:
        return self.path / "recovered.diff"  # #14479: the last whole copy of the change while the run lived

    @property
    def test_log(self) -> Path:
        return self.path / "test.log"

    @property
    def agent_log(self) -> Path:
        return self.path / "agent.log"

    @property
    def node_stderr(self) -> Path:
        return self.path / "node.stderr"

    @property
    def node_argv_log(self) -> Path:
        return self.path / "node.argv.log"  # #14140: one docker argv per container start

    @property
    def mock_requests(self) -> Path:
        return self.path / "mock-requests.jsonl"  # #14140: the mock's TCODE_MOCK_RECORD file, copied back

    def create(self) -> None:
        """Make the run directory, readable by the owner only."""
        self.path.mkdir(parents=True, mode=0o700, exist_ok=False)

    def exists(self) -> bool:
        return self.run_json.is_file()

    def load(self) -> dict[str, Any]:
        """Read `run.json`."""
        return json.loads(self.run_json.read_text())

    def save(self, state: dict[str, Any]) -> None:
        """Replace `run.json` atomically."""
        write_atomic(self.run_json, dump_json(state))

    def read_events(self, after_seq: int = -1) -> list[dict[str, Any]]:
        """Every event envelope in `events.jsonl` whose `seq` is above `after_seq`.

        #14192: text after the last newline is a line cut off by a full disk, or still being written: not an event.
        """
        if not self.events.exists():
            return []
        out = []
        for line in self.events.read_text(errors="replace").split("\n")[:-1]:
            if not line.strip():
                continue
            env = json.loads(line)
            if int(env.get("seq", -1)) > after_seq:
                out.append(env)
        return out

    def stderr_tail(self, limit: int = 400) -> str:
        """The last `limit` characters the node pipe wrote to stderr."""
        if not self.node_stderr.exists():
            return ""
        return self.node_stderr.read_text(errors="replace")[-limit:].strip()


def pid_alive(pid: int | None) -> bool:
    """Whether a process with `pid` exists (signal 0)."""
    if not pid:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True
