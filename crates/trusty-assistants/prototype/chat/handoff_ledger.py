"""Read-only fold of an assistant's handoff ledger, for the delegated-tasks panel.

Why: the console route that serves delegated tasks exists only in PR #12556.
Until a stack's console has it, the prototype reads the ledger ``ta handoff``
writes (``crates/trusty-assistants/src/handoff/mod.rs``) itself (MB1796,
#12453). The rules mirror the route (``trusty-console``
``assistants_uds/handoffs.rs``) so the panel reads the same from either source.
What: ``read_ledger`` reads at most ``WINDOW_BYTES`` from the end of
``<home>/stores/handoffs.jsonl`` without a lock and without writing, and folds
it per key: harness, time and title from the key's first intent; outcome from
its latest completion, or ``outcome_unknown`` for an open intent, except an
open intent on the file's last line, which is ``pending``. A line that is not
a version-1 record adds one to ``skipped``; if it still names ``"kind":
"done"`` and a known key, that task reads ``outcome_unknown``. A completion
with no intent before it is ignored. Tasks are newest first.
Test: ``test_ledger.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import json
import os
import stat
from pathlib import Path
from typing import Any, Optional

LEDGER_FILE = "handoffs.jsonl"
RECORD_VERSION = 1
WINDOW_BYTES = 4 * 1024 * 1024  # as the route's LEDGER_WINDOW_BYTES
TITLE_MAX = 60
HARNESSES = ("tm", "tc")
DONE_OUTCOMES = ("dispatched", "failed", "outcome_unknown")


def ledger_path(assistants_dir: Path, aid: str) -> Path:
    return assistants_dir / aid / "stores" / LEDGER_FILE


def _window(path: Path, window: int) -> Optional[tuple[bytes, bool]]:
    """The last ``window`` bytes as whole lines and whether the head was cut; None when absent."""
    try:
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NONBLOCK", 0))
    except FileNotFoundError:
        return None
    with os.fdopen(fd, "rb") as fh:
        st = os.fstat(fh.fileno())
        if not stat.S_ISREG(st.st_mode):
            raise OSError("the handoff ledger is not a regular file")
        start = max(st.st_size - window, 0)
        frm = max(start - 1, 0)  # one byte early: a window on a line boundary keeps that line
        fh.seek(frm)
        body = fh.read(window + (start - frm))
    if start > 0:
        cut = body.find(b"\n")
        body = body[cut + 1 :] if cut >= 0 else b""
    return body, start > 0


def _is_str(rec: dict[str, Any], *keys: str) -> bool:
    return all(isinstance(rec.get(k), str) for k in keys)


def _record(line: bytes) -> Optional[dict[str, Any]]:
    """A valid version-1 intent or done record, else None."""
    try:
        rec = json.loads(line.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None
    if not isinstance(rec, dict) or type(rec.get("v")) is not int or rec["v"] != RECORD_VERSION:
        return None
    if rec.get("kind") == "intent" and _is_str(rec, "key", "at", "task") and rec.get("target") in HARNESSES:
        return rec
    result = rec.get("result")
    if rec.get("kind") == "done" and _is_str(rec, "key") and isinstance(result, dict):
        if result.get("outcome") in DONE_OUTCOMES:
            return rec
    return None


def _loose_done_key(line: bytes) -> Optional[str]:
    """The key of an unreadable line that still names ``"kind": "done"``."""
    try:
        rec = json.loads(line.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None
    if isinstance(rec, dict) and rec.get("kind") == "done" and isinstance(rec.get("key"), str):
        return rec["key"]
    return None


def fold(raw: bytes) -> dict[str, Any]:
    """``{"tasks", "skipped"}`` from whole ledger lines; see the module doc for the rules."""
    tasks: list[dict[str, str]] = []
    skipped = 0
    by_key: dict[str, int] = {}
    if raw:
        lines = (raw[:-1] if raw.endswith(b"\n") else raw).split(b"\n")
        for n, line in enumerate(lines):
            open_state = "pending" if n == len(lines) - 1 else "outcome_unknown"
            rec = _record(line)
            if rec is None:
                skipped += 1
                key = _loose_done_key(line)
                if key is not None and key in by_key:
                    tasks[by_key[key]]["outcome"] = "outcome_unknown"
            elif rec["kind"] == "intent":
                if rec["key"] in by_key:
                    tasks[by_key[rec["key"]]]["outcome"] = open_state
                else:
                    by_key[rec["key"]] = len(tasks)
                    tasks.append({"key": rec["key"], "harness": rec["target"], "at": rec["at"],
                                  "outcome": open_state, "title": rec["task"][:TITLE_MAX]})
            elif rec["key"] in by_key:
                tasks[by_key[rec["key"]]]["outcome"] = rec["result"]["outcome"]
    tasks.reverse()
    return {"tasks": tasks, "skipped": skipped}


def read_ledger(path: Path, window: int = WINDOW_BYTES) -> Optional[dict[str, Any]]:
    """``{"tasks", "skipped", "truncated"}`` for the ledger at ``path``; None when the file is absent.

    Raises ``OSError`` when the path is not a regular file or cannot be read.
    """
    read = _window(path, window)
    if read is None:
        return None
    body, truncated = read
    return {**fold(body), "truncated": truncated}
