"""proxy_metrics.py — one JSONL metrics record per proxy request (#13697).

Why: the study reports discovery and authorization round trips and bytes for
  Arm B, and the Architect ruled that `tool_call` bytes and round trips are
  reported apart from the four index-path tools.
What: `MetricsLog.record(**fields)` appends one JSON line to
  `<dir>/tool-proxy-<run_label>.jsonl`. The directory comes from
  `--metrics-dir` or `TOOL_PROXY_METRICS_DIR`; with neither, nothing is
  written. `kind_of(method, tool)` labels a record `call_through`
  (`tool_call`), `discovery` (the other four proxy tools) or `protocol`
  (initialize, tools/list and the rest). Argument values are never logged.
  `response_bytes` counts the wire line; `content_text_bytes` the result text the model gets.
  A record that cannot be written raises MetricsError; it is never dropped.
Test: scripts/tool_proxy/tests/test_tool_proxy.py (`MetricsTests`).
"""

from __future__ import annotations

import json
import os
import re
import threading
import time
from typing import Any

DISCOVERY_TOOLS = frozenset({"tool_index", "tool_describe", "tool_load", "tool_check"})


def kind_of(method: str, tool: str | None) -> str:
    """`call_through` for tool_call, `discovery` for the other four, `protocol` otherwise."""
    if method == "tools/call" and tool == "tool_call":
        return "call_through"
    if method == "tools/call" and tool in DISCOVERY_TOOLS:
        return "discovery"
    return "protocol"


class MetricsError(Exception):
    """A metrics record could not be written; the run that lost it is invalid."""


def content_text_bytes(result: object) -> int:
    """UTF-8 bytes of the `text` items in a tool result's `content`: what the model receives as text."""
    if not isinstance(result, dict) or not isinstance(result.get("content"), list):
        return 0
    return sum(
        len(item["text"].encode("utf-8"))
        for item in result["content"]
        if isinstance(item, dict) and item.get("type") == "text" and isinstance(item.get("text"), str)
    )


class MetricsLog:
    """Append-only JSONL writer; a None directory disables it.

    Why/What: a lost record makes a study run invalid, so the target is opened once at
    construction (an unwritable target raises OSError there) and `record` raises
    MetricsError instead of dropping a row. `failed` stays set after the first failure.
    Test: `MetricsTests.test_unwritable_metrics_is_never_silent`.
    """

    def __init__(self, directory: str | None, run_label: str) -> None:
        self.run_label = run_label
        self.path: str | None = None
        self.failed: str | None = None
        self._lock = threading.Lock()
        if directory:
            os.makedirs(directory, exist_ok=True)
            safe = re.sub(r"[^A-Za-z0-9._-]", "_", run_label) or "run"
            self.path = os.path.join(directory, f"tool-proxy-{safe}.jsonl")
            with open(self.path, "a", encoding="utf-8"):  # #13697: fail at startup, not on the first record
                pass

    def record(self, **fields: Any) -> None:
        if self.path is None:
            return
        row = {"ts": round(time.time(), 3), "run_label": self.run_label, **fields}
        try:
            line = json.dumps(row, separators=(",", ":"), ensure_ascii=False) + "\n"
            with self._lock, open(self.path, "a", encoding="utf-8") as fh:
                fh.write(line)
        except (OSError, TypeError, ValueError) as exc:
            self.failed = f"metrics record lost ({self.path}): {exc}"
            raise MetricsError(self.failed) from exc
