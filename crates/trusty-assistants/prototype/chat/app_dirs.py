"""Platform app directories for the chat prototype's derived files (#12453).

Why: the Mac deploy runs without ``--run-dir``, so run state, the tool
ledger, attachments and briefs need a per-user home that is neither the
repo, an assistant home (``--assistants-dir``) nor a document root.
What: ``default_layout`` looks the root up from the platform, stdlib only.
macOS: ``~/Library/Application Support/trusty-assistants/`` for everything.
Linux: ``$XDG_STATE_HOME`` (default ``~/.local/state``) for run state and the
ledger, ``$XDG_DATA_HOME`` (default ``~/.local/share``) for attachments and
briefs, each under ``trusty-assistants/``. Any other platform raises
``AppDirsError``. Each assistant gets ``<root>/<id>/``; shared server state
(pid file, server log) sits beside them in ``<state>/_shared/``, a name no
assistant id may take (``check_assistant_id``).
Test: ``test_app_dirs.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import os
import re
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Mapping, Optional

APP = "trusty-assistants"
SHARED = "_shared"  # reserved: never an assistant id
PID_FILE = "server.pid"
ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")


class AppDirsError(Exception):
    """No default app dir on this platform, or one that would sit somewhere forbidden."""


def check_assistant_id(aid: str) -> str:
    """Return ``aid`` if it is a plain id (one path segment) and not the reserved name."""
    if not isinstance(aid, str) or not ID_RE.match(aid):
        raise ValueError(f"bad assistant id {aid!r}")
    if aid == SHARED:
        raise ValueError(f"assistant id {aid!r} is reserved for shared server state")
    return aid


@dataclass(frozen=True)
class Layout:
    """Where derived files go: ``data`` holds workspaces, ``state`` ledgers and shared state."""

    data: Path
    state: Path

    @property
    def shared(self) -> Path:
        return self.state / SHARED

    def check_outside(self, forbidden: Optional[Path]) -> None:
        """Refuse a layout whose roots sit inside ``forbidden`` (the assistant homes)."""
        if forbidden is None:
            return
        bad = Path(forbidden).resolve()
        for root in (self.data, self.state):
            if root.resolve() == bad or bad in root.resolve().parents:
                raise AppDirsError(f"app dir {root} is inside {bad}; derived files never go in assistant homes")


def _xdg(env: Mapping[str, str], name: str, home: Path, fallback: str) -> Path:
    # The XDG spec ignores a relative value.
    value = env.get(name, "")
    return Path(value) if value and os.path.isabs(value) else home / fallback


def default_layout(platform: Optional[str] = None, env: Optional[Mapping[str, str]] = None) -> Layout:
    """The platform's app dirs for ``trusty-assistants``; ``AppDirsError`` elsewhere.

    Test: ``test_app_dirs.DefaultLayoutTests``.
    """
    platform = sys.platform if platform is None else platform
    env = os.environ if env is None else env
    home_text = env.get("HOME", "")
    if not home_text:
        raise AppDirsError("HOME is not set; pass --run-dir")
    home = Path(home_text)
    if platform == "darwin":
        root = home / "Library" / "Application Support" / APP
        return Layout(data=root, state=root)
    if platform.startswith("linux"):
        return Layout(
            data=_xdg(env, "XDG_DATA_HOME", home, ".local/share") / APP,
            state=_xdg(env, "XDG_STATE_HOME", home, ".local/state") / APP,
        )
    raise AppDirsError(f"no default app dir on platform {platform!r}; pass --run-dir")



@dataclass(frozen=True)
class Plan:
    """The paths ``server.build`` uses: workspaces, the ledger mirror and the pid file."""

    run_dir: Path
    ledger: Optional[Path]  # one file for every assistant
    ledger_root: Optional[Path]  # else <ledger_root>/<assistant>/ledger.jsonl
    pid_file: Optional[Path]


def plan(
    run_dir: Optional[Path],
    ledger: Optional[Path],
    assistants_dir: Optional[Path],
    legacy_ledger: Path,
    platform: Optional[str] = None,
    env: Optional[Mapping[str, str]] = None,
) -> Plan:
    """``--run-dir`` keeps the old layout (tests, a remote host's ``run.sh``); else the platform layout.

    An explicit ``--ledger`` is one file in either mode.
    Test: ``test_app_dirs.PlanTests``.
    """
    if run_dir is not None:
        return Plan(run_dir, ledger or legacy_ledger, None, None)
    layout = default_layout(platform, env)
    layout.check_outside(assistants_dir)
    return Plan(layout.data, ledger, None if ledger else layout.state, layout.shared / PID_FILE)
