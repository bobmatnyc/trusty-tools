"""The thread-name line a reply ends with, and its removal (#12617).

Why: a thread names itself from the model's own reply, with no second model
call. The console ask takes one question string and answers one final text,
so the request rides on the question and the name rides on the answer's last
line; the server strips that line before anything is shown.
What: ``ask_text`` appends the ``ta-request`` format note
(``owner_requests.FORMAT_NOTE``, #12453 Part F) and then ``NAME_REQUEST`` to
the owner's question; ``strip_request`` takes both off again (the console
logs the question as sent).
``split_name`` removes every ``thread-name:`` line from a whole answer and
returns the last name; the line may carry a list or quote marker and
markdown emphasis or code marks (``**thread-name:** X``), in any case. ``NameFilter`` does the same on a stream: it holds
back only a partial line that could still become a name line, so no part of
the name line is ever sent, and newlines before a dropped line are dropped
with it. ``clean_name`` bounds a name.
Test: ``test_threads.NameFilterTests``, ``test_threads.LiveNameTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import re
from typing import Optional

import owner_requests

TAG = "thread-name:"
NAME_REQUEST = (
    "\n\n(Thread naming, not part of the question: end your reply with one last line of the form "
    "`thread-name: <a 2 to 6 word name for this conversation>`.)"
)
MAX_NAME = 80
# #12617: a list or quote marker, then emphasis or code marks around the tag, its colon, or the whole line:
# "thread-name: X", "**thread-name:** X", "*thread-name*: X", "`thread-name: X`", "- ...", "> ...".
_MARKS = r"[*_`]{0,3}"
_LINE_RE = re.compile(r"^\s*(?:(?:[-+]\s+|>\s*))*" + _MARKS + r"thread-name" + _MARKS + r":" + _MARKS + r"\s*(.*?)\s*$",
                      re.IGNORECASE)
_LEAD = " \t->+*_`"  # characters a name line may open with


def ask_text(question: str) -> str:
    """The question the console gets: the owner's text, the request-format note, then the naming request.

    Why: every chat ask goes through here, so one place fixes the order; the
    naming request stays last because the name line ends the reply, after any
    ``ta-request`` fence (#12453 Part F).
    What: ``question + owner_requests.FORMAT_NOTE + NAME_REQUEST``; nothing of
    either addition is stored or shown (``strip_request``).
    Test: ``test_request_note.NoteSendTests``.
    """
    return question + owner_requests.FORMAT_NOTE + NAME_REQUEST  # #12453: the request note rides on every ask


def strip_request(question: str) -> str:
    """The owner's text of a logged question, without the naming request or the request note."""
    if question.endswith(NAME_REQUEST):
        question = question[: -len(NAME_REQUEST)]
    note = owner_requests.FORMAT_NOTE  # #12453: a question logged before Part F carries no note
    return question[: -len(note)] if question.endswith(note) else question


def clean_name(raw: str) -> Optional[str]:
    """A name the header can show: one line, no wrapping quotes, at most ``MAX_NAME``; None when empty."""
    name = " ".join(str(raw).split()).strip("\"'`*_").strip().rstrip(".")
    if not name:
        return None
    return name if len(name) <= MAX_NAME else name[: MAX_NAME - 1].rstrip() + "…"


def name_of(line: str) -> Optional[str]:
    """The name a ``thread-name:`` line carries (``""`` when empty); None when ``line`` is not a name line."""
    m = _LINE_RE.match(line)
    return None if m is None else (clean_name(m.group(1)) or "")


def _maybe_name(partial: str) -> bool:
    """True while ``partial`` (a line with no newline yet) could still become a name line.

    It may hold back a line that turns out not to be one (``- a bullet`` until its newline); it
    never lets out the start of one, whatever marks open it (#12617).
    """
    head = re.sub(r"[*_`]", "", partial.lstrip(_LEAD)).lower()
    return head.startswith(TAG) or TAG.startswith(head)


class NameFilter:
    """Streamed reply text in, display text out; the name line never leaves.

    Why: a mock reply streams in chunks and a name line can be split across
    them (``"thread-"`` then ``"name: ..."``); a naive per-chunk strip would
    send the first half.
    What: ``feed`` returns the text safe to show now; ``finish`` settles the
    last line and returns ``(tail_text, name)``. Newlines are owed, not sent,
    until more shown text follows them, so a dropped trailing name line
    leaves no blank lines behind; with no name line dropped they are sent at
    the end, so the text is unchanged byte for byte.
    Test: ``test_threads.NameFilterTests``.
    """

    def __init__(self) -> None:
        self._held = ""  # the current line's text not yet shown
        self._open = False  # the current line's start was already shown
        self._owed = 0  # newlines to write before the next shown text
        self._dropped = False  # a name line was dropped since the last shown text
        self.name: Optional[str] = None

    def _show(self, text: str, out: list[str]) -> None:
        if text:
            out.append("\n" * self._owed + text)
            self._owed, self._dropped = 0, False

    def _end_line(self, line: str, out: list[str]) -> None:
        name = None if self._open else name_of(line)
        if name is None:
            self._show(line, out)
            self._owed += 1
        else:
            self._dropped = True
            if name:
                self.name = name
        self._open = False

    def feed(self, chunk: str) -> str:
        out: list[str] = []
        parts = (self._held + chunk).split("\n")
        self._held = parts.pop()
        for line in parts:
            self._end_line(line, out)
        if self._held and (self._open or not _maybe_name(self._held)):
            self._show(self._held, out)
            self._held, self._open = "", True
        return "".join(out)

    def finish(self) -> tuple[str, Optional[str]]:
        out: list[str] = []
        if self._held or not self._open:
            name = None if self._open else name_of(self._held)
            if name is None:
                self._show(self._held, out)
            else:
                self._dropped = True
                self.name = name or self.name
        if self._owed and not self._dropped:  # trailing newlines of a reply with no name line stay
            out.append("\n" * self._owed)
        self._held, self._open, self._owed = "", False, 0
        return "".join(out), self.name


def split_name(answer: str) -> tuple[str, Optional[str]]:
    """A whole answer without its name lines, and the last name (None when it has none).

    Test: ``test_threads.NameFilterTests.test_whole_answer_split``.
    """
    f = NameFilter()
    head = f.feed(answer)
    tail, name = f.finish()
    return head + tail, name
