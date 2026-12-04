"""One optional inline visualization per answer (#12453, MB1796 fourth iteration).

Why: an answer may carry one small table or bar chart drawn from its own
values, with its source shown. The console reply is a plain string, so the
visualization is read from the answer text. Nothing in the text is executed
or evaluated: it is parsed as JSON or as a Markdown table, then bounded.
What: ``extract(text)`` returns ``(text, viz)``, in this order:

1. A fenced ```` ```viz ```` JSON block. Valid: the block is cut from the
   text and ``viz`` is the normalised payload. Invalid: the text is kept
   whole and ``viz`` is ``{"kind": "unavailable", "reason": ...}``.
2. Else the first Markdown table, with an optional ``Source:`` line anywhere
   in the answer. The text is kept whole (the page's fallback); ``viz`` is a
   table payload carrying ``text``, the answer without the table and a
   consumed ``Source:`` line, which the page shows once the table is drawn.
   Over the bounds, ``viz`` is the unavailable marker and the text stands.
3. Else ``viz`` is None.

Payloads: ``{"kind": "bar", "title", "labels", "values", "source"}`` with
finite non-negative numbers, or ``{"kind": "table", "title", "columns",
"rows", "source"}`` with every cell a string.
Test: ``test_viz.ExtractTests``, ``test_viz.StreamVizTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import json
import math
import re
from typing import Any, Optional

MAX_BLOCK = 8 * 1024
MAX_BARS = 24
MAX_ROWS = 20
MAX_COLS = 8
MAX_TEXT = 80
MAX_SOURCE = 200
MAX_VALUE = 1e12
DEFAULT_SOURCE = "values in this answer"
BLOCK_RE = re.compile(r"```viz[ \t]*\r?\n(.*?)```", re.DOTALL)
SOURCE_RE = re.compile(r"^source\s*:\s*(.+)$", re.IGNORECASE)
SEP_CELL_RE = re.compile(r"^:?-+:?$")

Viz = dict[str, Any]


class VizError(ValueError):
    """The answer names a visualization that cannot be drawn."""


def unavailable(reason: str) -> Viz:
    return {"kind": "unavailable", "reason": reason}


def _text(value: Any, cap: int, what: str, empty: bool = True) -> str:
    """A label or cell: a string or a plain number, at most ``cap`` characters."""
    if isinstance(value, bool) or not isinstance(value, (str, int, float)):
        raise VizError(f"{what} is not text")
    out = value.strip() if isinstance(value, str) else str(value)
    if len(out) > cap or (not empty and not out):
        raise VizError(f"{what} is empty or longer than {cap} characters")
    return out


def _number(value: Any) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise VizError("bar value is not a number")
    if not math.isfinite(value) or not 0 <= value <= MAX_VALUE:
        raise VizError("bar value is negative, too large or not finite")
    return value


def _list(value: Any, low: int, high: int, what: str) -> list[Any]:
    if not isinstance(value, list) or not low <= len(value) <= high:
        raise VizError(f"{what} must be a list of {low} to {high} items")
    return value


def validate(obj: Any) -> Viz:
    """Return the normalised payload of a parsed viz block; raise ``VizError``."""
    if not isinstance(obj, dict):
        raise VizError("viz block is not a JSON object")
    title = _text(obj.get("title", ""), MAX_TEXT, "title")
    source = _text(obj.get("source") or DEFAULT_SOURCE, MAX_SOURCE, "source", empty=False)
    kind = obj.get("kind")
    if kind == "bar":
        labels = [_text(x, MAX_TEXT, "label", empty=False) for x in _list(obj.get("labels"), 1, MAX_BARS, "labels")]
        values = [_number(x) for x in _list(obj.get("values"), len(labels), len(labels), "values")]
        return {"kind": "bar", "title": title, "labels": labels, "values": values, "source": source}
    if kind == "table":
        columns = [_text(x, MAX_TEXT, "column", empty=False) for x in _list(obj.get("columns"), 1, MAX_COLS, "columns")]
        rows = [
            [_text(c, MAX_TEXT, "cell") for c in _list(r, len(columns), len(columns), "row")]
            for r in _list(obj.get("rows"), 1, MAX_ROWS, "rows")
        ]
        return {"kind": "table", "title": title, "columns": columns, "rows": rows, "source": source}
    raise VizError("kind must be table or bar")


def _reject_constant(name: str) -> Any:
    raise VizError(f"{name} is not a number")


def _from_block(raw: str) -> Viz:
    if len(raw) > MAX_BLOCK:
        raise VizError(f"viz block is over {MAX_BLOCK} bytes")
    try:
        obj = json.loads(raw, parse_constant=_reject_constant)
    except json.JSONDecodeError:
        raise VizError("viz block is not valid JSON") from None
    return validate(obj)


def _cells(line: str) -> list[str]:
    s = line.strip()
    s = s[1:] if s.startswith("|") else s
    s = s[:-1] if s.endswith("|") else s
    return [c.strip() for c in s.split("|")]


def _source_line(lines: list[str]) -> tuple[str, Optional[int]]:
    """The first ``Source:`` text and its line index; the default and None if absent."""
    for n, line in enumerate(lines):
        m = SOURCE_RE.match(line.replace("*", "").strip())  # "**Source:** x" too
        if m:
            return m.group(1).strip(), n
    return DEFAULT_SOURCE, None


def _from_markdown(text: str) -> Optional[tuple[Viz, str]]:
    """The first Markdown table (header, separator, a data row) and the text without it.

    The stripped text drops the table rows and a ``Source:`` line the caption
    consumed; it is the takeaway the page shows once the table is drawn.
    """
    lines = text.splitlines()
    for i in range(len(lines) - 2):
        if not lines[i].strip().startswith("|"):
            continue
        sep = _cells(lines[i + 1])
        if not lines[i + 1].strip().startswith("|") or not all(SEP_CELL_RE.match(c) for c in sep):
            continue
        body = []
        end = i + 2
        while end < len(lines) and lines[end].strip().startswith("|"):
            body.append(_cells(lines[end]))
            end += 1
        if not body:
            continue
        columns = _cells(lines[i])
        rows = [r + [""] * (len(columns) - len(r)) for r in body]
        source, at = _source_line(lines)
        found = validate({"kind": "table", "columns": columns, "rows": rows, "source": source[:MAX_SOURCE]})
        part = lambda lo, hi: "\n".join(x for n, x in enumerate(lines[lo:hi], lo) if n != at)  # noqa: E731
        before, after = part(0, i).rstrip(), part(end, len(lines)).strip()
        return found, (before + "\n\n" + after if before and after else before or after)
    return None


def extract(text: str) -> tuple[str, Optional[Viz]]:
    """Split an answer into the text to show and its one optional viz payload."""
    block = BLOCK_RE.search(text)
    if block is not None:
        try:
            found = _from_block(block.group(1))
        except VizError as e:
            return text, unavailable(str(e))
        before, after = text[: block.start()].rstrip(), text[block.end() :].strip()
        return (before + "\n\n" + after if before and after else before or after), found
    try:
        table = _from_markdown(text)
    except VizError as e:
        return text, unavailable(str(e))
    if table is None:
        return text, None
    found, takeaway = table
    return text, {**found, "text": takeaway}
