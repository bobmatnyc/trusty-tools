"""Scripted mock stream for the chat prototype (#12453, MB1796).

Why: the prototype must run with no provider call and no credential, so a
fixed script stands in for the assistant. All content is synthetic.
What: ``SCRIPT`` is an ordered list of steps. A ``Text`` step is a
conversational chunk for the browser. A ``Tool`` step is a tool call whose
name, arguments and result belong only in the server-side record (the
stand-in for the Intent Ledger); the browser sees an opaque marker instead.
Test: ``test_server.ChatStreamTests.test_chunks_arrive_in_order``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import struct
import zlib
from dataclasses import dataclass, field
from typing import Optional, Union

import thread_names


@dataclass(frozen=True)
class Text:
    """One conversational chunk shown in the thread."""

    text: str


@dataclass(frozen=True)
class Tool:
    """One tool call; its fields never leave the server."""

    name: str
    args: dict[str, str] = field(default_factory=dict)
    result: str = ""
    produces: Optional[tuple[str, bytes]] = None  # #12615: a file the step makes, shown under the result


def _png(width: int, height: int, rgb: tuple[int, int, int]) -> bytes:
    """A plain one-colour PNG, built with the standard library (a synthetic produced image)."""
    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    rows = b"".join(b"\x00" + bytes(rgb) * width for _ in range(height))
    head = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")


PLAN_FILE = ("weekly-plan.md", b"# Weekly plan (synthetic)\n\n- Tuesday: placeholder entry\n- Wednesday: placeholder entry\n"
             b"- Friday: placeholder entry\n- Note: fixture text only\n- Line six\n- Line seven is past the preview\n")
BOARD_FILE = ("board.png", _png(24, 16, (70, 110, 160)))


Step = Union[Text, Tool]

SCRIPT: tuple[Step, ...] = (
    Text("Sure. "),
    Text("Let me check the schedule first."),
    Tool(
        name="fixture_calendar_lookup",
        args={"range": "fixture-next-7-days"},
        result="fixture-result: 3 placeholder entries",
    ),
    Text("\n\nYou have three entries this week. "),
    Text("The first one is on Tuesday morning. "),
    Tool(
        name="fixture_note_search",
        args={"query": "fixture-weekly-plan"},
        result="fixture-result: 1 placeholder note",
        produces=PLAN_FILE,
    ),
    Text("I also found one note about the weekly plan. "),
    Text("Do you want a short summary of it?"),
    # #12617: the thread-name line, split over two chunks; the server never shows it.
    Text("\n\nthread-"),
    Text("name: Weekly schedule check"),
)
SCRIPT_NAME = "Weekly schedule check"


# Second scripted assistant (third iteration, assistant selector): a different
# reply and tool call, so a test can tell which assistant answered.
SCRIPT_B: tuple[Step, ...] = (
    Text("Noted. "),
    Tool(
        name="fixture_task_board",
        args={"board": "fixture-board-b"},
        result="fixture-result: 2 placeholder cards",
        produces=BOARD_FILE,
    ),
    Text("The board shows two open cards. "),
    Text("Shall I list them?"),
    Text("\nthread-name: Open board cards"),  # #12617
)
SCRIPT_B_NAME = "Open board cards"

# id -> (display name, instructions label, script). Synthetic; tests only.
MOCK_ASSISTANTS: dict[str, tuple[str, str, tuple[Step, ...]]] = {
    "mock-a": ("Mock A", "instructions: scripted fixture A (schedule helper)", SCRIPT),
    "mock-b": ("Mock B", "instructions: scripted fixture B (task-board helper)", SCRIPT_B),
}


# Fourth iteration (inline visualization): mock-a answers a question naming a
# chart or table with this one-chunk answer carrying a fenced viz block, so the
# page can demo it. Synthetic values.
VIZ_ANSWER = (
    "Here are the three placeholder entries by planned hours.\n\n"
    "```viz\n"
    '{"kind": "bar", "title": "Planned hours (synthetic)", "labels": ["Tue", "Wed", "Fri"],'
    ' "values": [2, 1.5, 3], "source": "fixture calendar, next 7 days"}\n'
    "```\n"
)
VIZ_TEXT = "Here are the three placeholder entries by planned hours."
VIZ_PAYLOAD = {
    "kind": "bar",
    "title": "Planned hours (synthetic)",
    "labels": ["Tue", "Wed", "Fri"],
    "values": [2, 1.5, 3],
    "source": "fixture calendar, next 7 days",
}
VIZ_SCRIPT: tuple[Step, ...] = (Text(VIZ_ANSWER),)


def script_for(assistant_id: str, script: tuple[Step, ...], question: str) -> tuple[Step, ...]:
    """The script a mock turn plays: mock-a's viz answer when asked for a chart or table."""
    asks = any(w in question.lower() for w in ("chart", "table"))
    return VIZ_SCRIPT if assistant_id == "mock-a" and asks else script


def text_chunks(script: tuple[Step, ...] = SCRIPT) -> list[str]:
    """Return the conversational chunks of ``script`` in order, as the browser gets them.

    #12617: the thread-name line is filtered out exactly as the server does it.
    """
    names = thread_names.NameFilter()
    out = [names.feed(s.text) for s in script if isinstance(s, Text)]
    out.append(names.finish()[0])
    return [c for c in out if c]


def tool_steps(script: tuple[Step, ...] = SCRIPT) -> list[Tool]:
    """Return the tool steps of ``script`` in order."""
    return [s for s in script if isinstance(s, Tool)]


def mock_edit(before: str, prompt: str, scope: str) -> str:
    """Mock-mode writing reply (#12602): the block in capitals, or one new paragraph. Synthetic; tests only."""
    if scope == "document":
        return f"Mock addition: {prompt.strip() or 'more text'}."
    return before.upper()
