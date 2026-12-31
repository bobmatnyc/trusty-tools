"""The thread-name line a reply ends with, and its removal (#12617).

Why: a thread names itself from the model's own reply, with no second model
call. The console ask takes one question string and answers one final text,
so the request rides on the question and the name rides on the answer's last
line; the server strips that line before anything is shown.
What: ``ask_text`` appends the ``ta-request`` format note
(``owner_requests.FORMAT_NOTE``, #12453 Part F) and then ``NAME_REQUEST`` to
the owner's question; ``strip_request`` takes both off again (the console
logs the question as sent).
``split_name`` removes the answer's name line and returns its name; the line
may carry a list or quote marker and markdown emphasis or code marks
(``**thread-name:** X``), in any case. #13196: only the last non-blank line
outside a ``` fence is the name line; any other ``thread-name:`` line is
shown. ``NameFilter`` does the same on a stream: it holds back a name line,
the blank lines around it and a partial line that could still become one, so
no part of the name line is ever sent. ``clean_name`` bounds a name.
Test: ``test_name_lines.NameLineCaseTests``, ``test_threads.NameFilterTests``, ``test_threads.LiveNameTests``.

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


def ask_text(question: str, shortcuts: bool = True, forms: bool = True) -> str:
    """The question the console gets: the owner's text, the shortcut and request-format notes, then the naming request.

    Why: every chat ask goes through here, so one place fixes the order; the
    naming request stays last because the name line ends the reply, after any
    ``ta-request`` fence (#12453 Part F).
    What: ``question + SHORTCUT_NOTE + FORMAT_NOTE + NAME_REQUEST``; nothing of
    any addition is stored or shown (``strip_request``). #14459: a digest
    (``shortcuts`` false) and a slash command, which the engine answers without
    a model, carry no shortcut note; a shortcut's result (``forms`` false) carries neither note. #12850: the ask
    engine takes them off by exact text (``owner_question`` in
    ``src/ask/owner_turns.rs``); change the wording or the order there too.
    Test: ``test_request_note.NoteSendTests``.
    """
    note = owner_requests.SHORTCUT_NOTE if shortcuts and not question.lstrip().startswith("/") else ""
    return question + note + (owner_requests.FORMAT_NOTE if forms else "") + NAME_REQUEST  # #12453, #14459


def strip_request(question: str) -> str:
    """The owner's text of a logged question, without the naming request or the request note."""
    if question.endswith(NAME_REQUEST):
        question = question[: -len(NAME_REQUEST)]
    # #12453, #14459: a question logged before a note existed carries none
    return question.removesuffix(owner_requests.FORMAT_NOTE).removesuffix(owner_requests.SHORTCUT_NOTE)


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


# #13196: the fence rule of the Rust `split_name` (src/ask/writing.rs, #13237), copied exactly: a fence line is
# any line whose start, after whitespace, is ```; a line is inside a fence when an odd count of fence lines stands
# above it. No ~~~ fences and no length matching. The page repeats this as FENCE_RE in static/index.html.
def _fence_after(fence: bool, line: str) -> bool:
    """Whether a fence is open after ``line``, given ``fence`` before it."""
    return not fence if line.lstrip().startswith("```") else fence


class NameFilter:
    """Streamed reply text in, display text out; only the reply's last name line is taken out.

    Why: a reply streams in chunks and its name line can be split across them
    (``"thread-"`` then ``"name: ..."``); a per-chunk strip would send the first
    half. Only the LAST non-blank line outside a fence names the thread
    (#13196), so a name line can only be judged once later text, or the end,
    arrives.
    What: ``feed`` returns the text safe to show now; ``finish`` settles the
    end and returns ``(tail_text, name)``. A name line outside a fence, the
    blank lines before it and after it are held until non-blank text follows
    (they are then shown as they are) or until ``finish`` (they are dropped and
    the line names the thread). A partial line that could still become a name
    line is held too. Newlines are owed, not sent, until more shown text
    follows. With no name taken, the shown text equals the input byte for
    byte. ``flush`` shows everything held and names nothing: the Pending action
    block that follows is the reply's end, not this text. It keeps the fence
    count, which runs from the reply's start.
    Test: ``test_name_lines.NameLineCaseTests``, ``test_threads.NameFilterTests``.
    """

    def __init__(self) -> None:
        self.name: Optional[str] = None
        self._reset()

    def _reset(self) -> None:
        self._line = ""  # the current line so far
        self._sent = 0  # characters of the current line already shown
        self._pend: list[str] = []  # held complete lines: blank lines, and at most one name line at ``_at``
        self._at: Optional[int] = None
        self._found = ""  # the name the held name line carries ("" when empty)
        self._owed = 0  # newlines to write before the next shown text
        self._fence = False  # an odd count of fence lines so far

    def _put(self, text: str, out: list[str]) -> None:
        out.append("\n" * self._owed + text)
        self._owed = 0

    def _release(self, count: int, out: list[str]) -> None:
        """Show the first ``count`` held lines as they are."""
        for line in self._pend[:count]:
            self._put(line, out)
            self._owed = 1
        del self._pend[:count]
        self._at = None if self._at is None or self._at < count else self._at - count

    def _end_line(self, out: list[str]) -> None:
        line, sent = self._line, self._sent
        self._line, self._sent = "", 0
        if sent:
            out.append(line[sent:])
            self._owed = 1
            self._fence = _fence_after(self._fence, line)
            return
        if not line.strip():  # a blank line is held, inside a fence too: it may trail the last line
            self._pend.append(line)
            return
        before, self._fence = self._fence, _fence_after(self._fence, line)
        name = None if before else name_of(line)
        if name is None:
            self._release(len(self._pend), out)
            self._put(line, out)
            self._owed = 1
        else:  # a name line outside a fence: an earlier held one is not the last line
            if self._at is not None:
                self._release(self._at + 1, out)
            self._pend.append(line)
            self._at, self._found = len(self._pend) - 1, name

    def feed(self, chunk: str) -> str:
        out: list[str] = []
        parts = chunk.split("\n")
        for i, part in enumerate(parts):
            self._line += part
            if i < len(parts) - 1:
                self._end_line(out)
        line = self._line
        if self._sent:
            out.append(line[self._sent:])
        elif line.strip() and (self._fence or not _maybe_name(line)):
            self._release(len(self._pend), out)
            self._put(line, out)
        else:
            return "".join(out)
        self._sent = len(line)
        return "".join(out)

    def finish(self) -> tuple[str, Optional[str]]:
        out: list[str] = []
        line, last = self._line, None
        if not self._sent and line.strip():
            last = None if self._fence else name_of(line)
            if last is not None and self._at is not None:
                self._release(self._at + 1, out)
        elif not self._sent and self._at is not None:  # held name line, then blank lines only
            last = self._found
        if last is None:  # no name: everything held is shown, trailing newlines included
            self._release(len(self._pend), out)
            if self._sent:
                out.append(line[self._sent:])
            elif line or self._owed:
                self._put(line, out)
        self.name = last or None
        self._reset()
        return "".join(out), self.name

    def flush(self) -> str:
        """Everything held, shown as it is; no name is taken. Fence state carries on (#13196)."""
        out: list[str] = []
        self._release(len(self._pend), out)
        if self._sent:
            out.append(self._line[self._sent:])
        elif self._line or self._owed:
            self._put(self._line, out)
        fence = _fence_after(self._fence, self._line) if self._line else self._fence
        self._reset()
        self._fence = fence  # #13196: fences count from the reply's start, as on the Rust side
        return "".join(out)


def split_name(answer: str) -> tuple[str, Optional[str]]:
    """A whole answer without its final name line, and that line's name (None when there is none).

    Why: #13196: only the reply's last non-blank line outside a ``` fence is
    its name line, by the same rule as the Rust ``split_name`` (#13237); a
    fenced example, a quoted one or one followed by more text stays shown.
    What: when that last line is a name line it is removed with the blank
    lines around it; any other answer comes back byte for byte. An empty name
    line is removed and names nothing.
    Test: ``test_name_lines.NameLineCaseTests``, ``test_threads.NameFilterTests.test_whole_answer_split``.
    """
    lines = answer.split("\n")
    fence = False
    last: Optional[int] = None
    for i, line in enumerate(lines):
        if line.strip():
            last = None if fence else i
        fence = _fence_after(fence, line)
    name = None if last is None else name_of(lines[last])
    if name is None:
        return answer, None
    kept = lines[:last]
    while kept and not kept[-1].strip():
        kept.pop()
    return "\n".join(kept), name or None
