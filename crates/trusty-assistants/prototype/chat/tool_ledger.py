"""Server-side record of tool events, keyed by turn id (#12453, MB1796).

Why: tool calls travel on a stream the screen never shows (brief MB1796).
``server.py`` sits at its size cap, so the record lives here.
What: an in-memory list, the only thing ``for_turn`` reads. It is mirrored
to JSON lines, either one ``path`` for every assistant (``--run-dir`` layout)
or one ``<root>/<assistant>/ledger.jsonl`` per assistant (app-dir layout).
The mirror is written only, never read back.
Test: ``test_server.py``, ``test_app_dirs.LedgerSplitTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import json
import threading
from pathlib import Path
from typing import Any, Optional

from app_dirs import check_assistant_id

LEDGER_FILE = "ledger.jsonl"


class ToolLedger:
    """Tool events in memory, mirrored to one file or one file per assistant."""

    def __init__(self, path: Optional[Path] = None, root: Optional[Path] = None) -> None:
        if path is not None and root is not None:
            raise ValueError("ToolLedger takes a path or a per-assistant root, not both")
        self._lock = threading.Lock()
        self._entries: list[dict[str, Any]] = []
        self._path = path
        self._root = root

    def file_for(self, assistant: str) -> Optional[Path]:
        """The mirror file an entry of ``assistant`` goes to; None when not mirrored."""
        if self._root is not None:
            return self._root / check_assistant_id(assistant) / LEDGER_FILE
        return self._path

    def record(self, entry: dict[str, Any]) -> None:
        with self._lock:
            self._entries.append(entry)
            path = self.file_for(str(entry.get("assistant", "")))
            if path is not None:
                path.parent.mkdir(parents=True, exist_ok=True)
                with path.open("a", encoding="utf-8") as fh:
                    fh.write(json.dumps(entry) + "\n")

    def for_turn(self, turn_id: str) -> list[dict[str, Any]]:
        with self._lock:
            return [e for e in self._entries if e["turn_id"] == turn_id]
