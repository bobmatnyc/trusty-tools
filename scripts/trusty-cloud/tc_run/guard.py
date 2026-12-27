"""Mock-run guards: the tcode build check and the empty credential chain (#14140).

Why: a Mac mock run started a stale tcode (0.8.4, no `echo-edit`), and an
unknown mock mode then built a live Bedrock client from whatever credential
the operator's environment held. A mock run must refuse such a binary before
any session, and must give tcode no credential to find.
What: tcode reports no list of its mock modes, so the check reads the build's
source: `tcode --version` prints `tcode <semver> (<short sha> <date>)`, and
that commit's tree, in this driver's own git checkout, must hold the
`TCODE_MOCK_RECORD` constant (`RECORD_MARK`; every mock run needs it) and the
requested mode's constant (`mode_mark`). A commit this checkout does not
have, or output of any other shape, is refused too: the build cannot be
proven. `check_node` asks the node for its tcode's version (`Node.tcode_version`).
`NO_CREDENTIAL_ENV` empties the AWS chain (no metadata address, no config or
credentials file); `local_mock_env` keeps only `PASS_ENV` from the driver's
environment, so no provider key or AWS variable passes, and points `HOME` at
an empty directory, so `~/.env.local`, `~/.aws` and the home's `.trusty-tools`
directory are not read.
Test: `tests.test_mock_guard`,
`tests.test_flow.FlowTest.test_a_stale_tcode_stops_the_start_before_any_session`,
`tests.test_flow.FlowTest.test_local_mock_run_gets_the_mock_mode_and_an_empty_credential_chain`.
"""
# #14140: mock-run guards.

from __future__ import annotations

import json
import re
import subprocess
from pathlib import Path
from typing import Any, Mapping

# The driver's own checkout: the history a tcode build sha is checked against.
DRIVER_TREE = Path(__file__).resolve().parent
# #14139: the build is judged by its tree's content, never by a commit that a squash can remove. The driver
# reads the record log of every mock run, so the build's tree must define `TCODE_MOCK_RECORD`.
RECORD_MARK = ("crates/trusty-code/src/task/mock_llm_requests.rs",
               'pub const MOCK_RECORD_ENV: &str = "TCODE_MOCK_RECORD";')
MODE_DIR = "crates/trusty-code/src/task"   # each mode is a `pub const MOCK_LLM_*: &str = "<mode>";` here
# Each `TCODE_MOCK_LLM` value the driver knows.
MOCK_MODES = ("echo", "echo-fanout", "echo-recall", "echo-search", "echo-soak", "echo-soak-load", "echo-slow",
              "echo-wait", "send-email", "record", "echo-edit")
VERSION_LINE = re.compile(r"(?m)^tcode (\S+) \(([0-9a-f]{7,40}) (\S+)\)$")
NO_CREDENTIAL_ENV = {"AWS_EC2_METADATA_DISABLED": "true", "AWS_CONFIG_FILE": "/dev/null",
                     "AWS_SHARED_CREDENTIALS_FILE": "/dev/null"}
# `0` turns off tcode's compaction of the PM history every 8 PM turns; its two size limits stay. `tcode serve` reads
# it per task, and it wins over the target repository's settings.json.
PM_HISTORY_ENV = {"TCODE_CADENCE_TURNS": "0"}
CODER_MODE = "micro"
PASS_ENV = ("PATH", "LANG", "TERM", "TZ", "TMPDIR", "USER", "LOGNAME", "SHELL")


class GuardError(Exception):
    """A tcode the driver will not start a mock run with."""


def check_mode(mode: str) -> None:
    """Refuse a mock mode no tcode build is known to have."""
    if mode not in MOCK_MODES:
        raise GuardError(f"unknown mock mode {mode!r}; known: {', '.join(sorted(MOCK_MODES))}")


def mode_mark(mode: str) -> tuple[str, str]:
    """The path and the line that define `mode` in a tcode tree."""
    return MODE_DIR, f'&str = "{mode}";'


def _tree_has(commit: str, mark: tuple[str, str], tree: Path) -> bool:
    """#14139: whether `commit`'s tree holds `mark` (path, fixed string); any git error refuses (fail closed)."""
    path, needle = mark
    try:
        argv = ["git", "-C", str(tree), "grep", "-q", "-F", "-e", needle, commit, "--", f":(top){path}"]
        proc = subprocess.run(argv, capture_output=True, timeout=60)   # `:(top)`: the path is from the repo root
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise GuardError(f"cannot check the tcode build: {exc}") from None
    if proc.returncode not in (0, 1):
        raise GuardError(f"cannot check the tcode build: git grep: {proc.stderr.decode(errors='replace')[-200:]}")
    return proc.returncode == 0


def check_build(text: str, mode: str, tree: Path = DRIVER_TREE) -> str:
    """Why: a stale or unknown tcode must stop a mock run before any session (#14140).
    What: returns the `tcode <semver> (<sha> <date>)` line of `text` when that sha's tree in `tree` holds
    `RECORD_MARK` and `mode_mark(mode)`; raises `GuardError` otherwise, and when the sha is unknown.
    Test: `tests.test_mock_guard.BuildCheckTest`.
    """
    check_mode(mode)
    match = VERSION_LINE.search(text)
    if not match:
        raise GuardError(f"`tcode --version` printed {text.strip()[:200]!r}, not `tcode <semver> (<sha> <date>)`: "
                         "cannot tell the build")
    semver, sha = match.group(1), match.group(2)
    try:
        full = subprocess.run(["git", "-C", str(tree), "rev-parse", "--verify", "--quiet", f"{sha}^{{commit}}"],
                              capture_output=True, text=True, timeout=60).stdout.strip()
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise GuardError(f"cannot check the tcode build: {exc}") from None
    if not full:
        raise GuardError(f"tcode {semver} ({sha}): commit {sha} is not in this checkout's history, so the driver "
                         f"cannot prove it has mock mode {mode!r}; rebuild tcode from this checkout")
    if not _tree_has(full, RECORD_MARK, tree):  # #14139: content, not ancestry
        raise GuardError(f"stale tcode {semver} ({sha}): its tree has no TCODE_MOCK_RECORD; "
                         "rebuild tcode from this checkout")
    if not _tree_has(full, mode_mark(mode), tree):
        raise GuardError(f"tcode {semver} ({sha}) lacks mock mode {mode!r}; rebuild tcode from this checkout")
    return match.group(0)


def check_node(node: Any, mode: str) -> str:
    """The node's tcode version line, checked by `check_build`; raises `GuardError` or the node's error."""
    return check_build(node.tcode_version(), mode)


def local_mock_env(environ: Mapping[str, str], home: str, mode: str, record: str) -> dict[str, str]:
    """The whole env of a local mock tcode: `PASS_ENV` and `LC_*` only, `PM_HISTORY_ENV`, the empty chain, the mode."""
    env = {k: v for k, v in environ.items() if k in PASS_ENV or k.startswith("LC_")}
    return {**env, "HOME": home, **PM_HISTORY_ENV, **NO_CREDENTIAL_ENV, "TCODE_MOCK_LLM": mode,
            "TCODE_MOCK_RECORD": record}


def mode_problem(reply: Any) -> str | None:
    """Why: a tcode from before `coder_mode` ignores the field and runs its delegates in the normal mode.
    What: `None` when the `task.run` reply's `coder_mode` is exactly `CODER_MODE`; else what was asked and what came
    back. tcode sends `"micro"` or null there.
    Test: `tests.test_flow.FlowTest.test_a_first_reply_that_does_not_confirm_micro_fails_the_start_and_ends_the_run`.
    """
    fields = reply if isinstance(reply, dict) else {}
    got = fields.get("coder_mode")
    if got == CODER_MODE:
        return None
    back = f"coder_mode {json.dumps(got)}" if "coder_mode" in fields else "no coder_mode"
    return (f'task.run asked for coder_mode "{CODER_MODE}", but the reply had {back}: '
            "this tcode does not confirm that its delegated agents run in that mode")
