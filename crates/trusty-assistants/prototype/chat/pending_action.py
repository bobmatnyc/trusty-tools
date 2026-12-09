"""The Pending action block is shown as stored (#12453).

Why: the assistant engine ends an answer that needs the owner's approval with
a ``Pending action <id> (reply yes to approve):`` header and the stored
display text in a fence. The owner approves on the strength of that block, so
the window must not remove or redraw any part of it. Every text transform
(the ``thread-name:`` strip, the viz extraction, the table and ``Source``
handling) would otherwise change it.
What: the block starts at the FIRST line that starts with ``Pending action ``
(case-sensitive, at the line start) and runs to the end of the reply. This
module is the one place that decides where it starts. ``split`` cuts a whole
reply into ``(head, block)``; ``PendingGate`` does the same on a stream and
holds back only a partial line that could still become the header. ``process``
is the whole-reply pipeline (name strip, then viz extraction, on the head
only) used by the live stream and by history. The mock stream uses the gate.
``split_block_name`` takes a ``thread-name:`` line out of the block when it
stands outside the block's fences; the fenced display stays byte for byte.
Test: ``test_pending_action``, ``test_name_hidden.BlockTailTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import re
from typing import Any, Optional

import thread_names
import viz

# #12453: the page repeats this rule as PENDING_HEADER / splitPending in static/index.html; change both together.
HEADER = "Pending action "
_FENCE_RE = re.compile(r"`{3,}")  # #12453: approval.rs pending_block writes a bare backtick fence line


class PendingGate:
    """Streamed reply text in, ``(head_text, block_text)`` out; the block starts at the header line.

    Why: a mock chunk can end inside the header (``"Pending "`` then ``"action ..."``).
    What: ``feed`` returns text before the block and text of the block; once the
    block has started every later chunk is block text, untouched. ``finish``
    returns a held partial line that never became a header, as head text.
    Test: ``test_pending_action.GateTests``.
    """

    def __init__(self) -> None:
        self.in_block = False
        self._held = ""
        self._bol = True  # the next text begins a line

    def feed(self, chunk: str) -> tuple[str, str]:
        if self.in_block:
            return "", chunk
        buf, self._held = self._held + chunk, ""
        for i in range(len(buf)):
            if (i > 0 and buf[i - 1] == "\n" or i == 0 and self._bol) and buf.startswith(HEADER, i):
                self.in_block = True
                return buf[:i], buf[i:]
        last = buf.rfind("\n") + 1 if "\n" in buf else (0 if self._bol else -1)
        tail = buf[last:] if last >= 0 else ""
        if tail and HEADER.startswith(tail):  # a line start that may still become the header
            self._held, self._bol = tail, True
            return buf[:last], ""
        self._bol = buf.endswith("\n") if buf else self._bol
        return buf, ""

    def finish(self) -> str:
        held, self._held = self._held, ""
        return held


def split(text: str) -> tuple[str, str]:
    """A whole reply as ``(head, block)``; the block is empty when there is no header line."""
    gate = PendingGate()
    head, block = gate.feed(text)
    return head + gate.finish(), block


def attach(out: str, block: str) -> str:
    """Transformed text followed by the block, a blank line between them; the block alone when the text is blank."""
    return out.rstrip() + "\n\n" + block if out.strip() else block


def _join(out: str, block: str, head: str) -> str:
    """The transformed head followed by the block; an unchanged head keeps its own newlines."""
    return out + block if out == head and out.strip() else attach(out, block)


def split_block_name(block: str) -> tuple[str, Optional[str]]:
    """``block`` without its ``thread-name:`` lines outside any fence, and the last name; an unnamed block is unchanged.

    Why: the model is asked to END its reply with the name line, so a name line
    after the block, or after a header the model wrote itself, falls inside the
    block (#12453).
    What: a line of three or more backticks opens a fence and the same line
    closes it; a line inside a fence is never touched, nor is the header line.
    Every other name line is dropped; when one was dropped, blank lines left at
    the end of a block with no open fence go with it.
    Test: ``test_name_hidden.BlockTailTests``.
    """
    lines = block.split("\n")
    kept: list[str] = []
    fence: Optional[str] = None
    name: Optional[str] = None
    for line in lines:
        if fence is None:
            found = thread_names.name_of(line) if kept else None
            if found is not None:
                name = found or name
                continue
            if _FENCE_RE.fullmatch(line):
                fence = line
        elif line == fence:
            fence = None
        kept.append(line)
    if len(kept) == len(lines):
        return block, None
    while fence is None and kept and not kept[-1].strip():
        kept.pop()
    return "\n".join(kept), name


def hide_names(text: str) -> str:
    """``text`` with every ``thread-name:`` line outside the block's fences removed; clean text comes back unchanged.

    Why: a saved reply is served again on every thread read, and one saved by an
    older build or another writer may still hold its name line (#12453).
    What: the same strip ``process`` makes, with no viz extraction.
    Test: ``test_name_hidden.StoredLineTests``, ``test_name_hidden.BlockTailTests``.
    """
    head, block = split(text)
    body, _ = thread_names.split_name(head)
    return _join(body, split_block_name(block)[0], head) if block else body


def process(reply: str) -> tuple[str, Optional[dict[str, Any]], Optional[str]]:
    """A whole reply as ``(text to show, viz, thread name)``; the block loses only a name line outside its fences."""
    head, block = split(reply)
    body, name = thread_names.split_name(head)
    text, found = viz.extract(body)
    if not block:
        return text, found, name
    block, late = split_block_name(block)  # #12453: a name line after the block is the later one
    name = late or name
    if found is not None and "text" in found:  # a table viz: the page redraws the reply from this takeaway
        found = {**found, "text": attach(found["text"], block)}
    return _join(text, block, head), found, name
