"""One temporary Telegram draft and the native typing sign per private text turn (#14098).

Why: the owner wants "Thinking…" when a model call really starts and the
tool's label while a tool runs, in Telegram too, with no extra chat messages.
What: ``Timeline`` turns the chat stream's ``inference`` and ``tool`` events
into draft text: nothing before the first model start, "Thinking…" while a
model call runs, the tool's label while a tool runs, "Thinking…" again on the
next model call, with the step's own seconds only while that step runs, and
the last few finished steps. ``Preview`` sends that text as one draft and the
typing sign, never more than one Bot API call per ``MIN_INTERVAL``.

Platform limits (Telegram Bot API, https://core.telegram.org/bots/api and
https://core.telegram.org/bots/faq):
- ``sendMessageDraft`` works in private chats only. A draft is "a temporary
  30-second preview": it is shown again with the same ``draft_id`` within
  ``DRAFT_REFRESH`` so it never lapses mid-turn, and the ordinary
  ``sendMessage`` that follows the turn finishes it. ``draft_id`` must be
  non-zero. The API has no call that removes a draft, so a failed turn ends it
  with the turn's one failure message (``channel.Channel.converse``), never by
  waiting out the 30 s.
- ``sendChatAction`` shows its status for "5 seconds or less", so typing is
  sent again every ``TYPING_EVERY``; the bot's next message clears it.
- "In a single chat, avoid sending more than one message per second": the
  draft and the typing sign share one budget of one call per ``MIN_INTERVAL``.
- No draft-specific rate limit is published; the shared budget applies.
Each status call is bounded in the Rust transport (900 ms), so a slow call
never holds the final send.

Never forward raw event data, assistant narration, arguments, identifiers or
results: only the step kind, its state, an approved display name and seconds.
Test: ``test_activity.Activity``, ``test_activity.Schedule``,
``test_activity.Lifecycle``.
"""

from collections import deque
import secrets
import threading
import time

MIN_INTERVAL = 1.0  # one Bot API call per second per chat, draft and typing together
TYPING_EVERY = 4.5  # under the 5 s a chat action lasts
DRAFT_REFRESH = 20.0  # under the 30 s a draft lasts

_TOOLS = {
    "get_train_schedule": "Metro-North departures",
    "get_train_alerts": "Metro-North alerts",
    "gmail_search": "Gmail search",
    "gmail_list_messages": "Gmail",
    "gmail_read": "Gmail",
    "search_gmail_messages": "Gmail search",
    "get_gmail_message_content": "Gmail",
    "calendar_list_events": "Calendar",
    "calendar_availability": "Calendar availability",
    "calendar_conflicts": "Calendar conflicts",
    "get_events": "Calendar",
    "list_events": "Calendar",
    "memory_recall": "Memory lookup",
    "memory_list": "Memory lookup",
    "slack_search": "Slack search",
    "slack_read_thread": "Slack thread",
    "web_search": "Web search",
    "document_read": "Document reader",
    "about_me": "Profile lookup",
    "service_directory": "Service directory",
}
THINKING = "Thinking…"


def tool_label(name):
    """The approved label of ``name``, its ``mcp__<server>__`` prefix stripped; else "Tool call"."""
    key = name.rsplit("__", 1)[-1] if isinstance(name, str) else ""
    return _TOOLS.get(key, "Tool call")


class Timeline:
    """The draft text of one turn, from its real model and tool steps only."""

    def __init__(self):
        self.step = None  # (kind, label, start) of the step running now
        self.recent = deque(maxlen=3)
        self.models = self.tools = 0

    def receive(self, kind, data, now=None):
        now = time.monotonic() if now is None else now
        if kind not in ("inference", "tool") or not isinstance(data, dict):
            return  # a keepalive or a dispatch is never a step
        state = data.get("state")
        if state not in ("running", "done", "failed"):
            return
        label = THINKING if kind == "inference" else tool_label(data.get("name"))
        if state == "running":
            self.step = (kind, label, now)
            return
        if kind == "inference":
            self.models += 1
        else:
            self.tools += 1
        self.recent.append(("✓ " if state == "done" else "× ") + ("Model call" if kind == "inference" else label))
        if self.step is not None and self.step[0] == kind:
            self.step = None

    def render(self, now=None):
        """The draft text, or ``None`` before the first model start."""
        now = time.monotonic() if now is None else now
        if self.step is None and not self.recent:
            return None
        if self.step is None:
            head = "⚙ Working"
        else:
            _, label, start = self.step
            head = f"⚙ {label} · {int(now - start)}s"
        lines = [head, *self.recent]
        if self.models + self.tools > 3:
            lines.append(f"Model calls: {self.models} · Tool calls: {self.tools}")
        return "\n".join(lines)


class Preview:
    """The draft and typing worker of one turn; stopped before the final send.

    ``tick(now)`` makes at most one Bot API call: typing when it is due, else
    the draft when its text changed or it nears its 30 s end. ``run`` ticks
    once per ``MIN_INTERVAL``. A draft call that fails stops drafts (a group
    chat, an older transport); a typing call that fails stops typing; with
    both stopped the worker ends.
    """

    def __init__(self, bot, owner, clock=time.monotonic):
        self.bot, self.owner, self.clock = bot, owner, clock
        self.draft = secrets.randbelow(2147483647) + 1  # the API needs a non-zero draft_id
        self.timeline = Timeline()
        self.stop = threading.Event()
        self.lock = threading.Lock()
        self.worker = threading.Thread(target=self.run, daemon=True)
        self.drafting = self.typing = True
        self.shown, self.shown_at, self.typed_at = None, None, None

    def __enter__(self):
        self.worker.start()
        return self.receive

    def __exit__(self, *exc):
        self.stop.set()
        self.worker.join()

    def receive(self, kind, data):
        with self.lock:
            self.timeline.receive(kind, data, self.clock())

    def tick(self, now):
        """One scheduling step at ``now``; the method called, or ``None``."""
        with self.lock:
            text = self.timeline.render(now)
        typing_due = self.typing and (self.typed_at is None or now - self.typed_at >= TYPING_EVERY)
        draft_due = self.drafting and text is not None and (
            text != self.shown or now - self.shown_at >= DRAFT_REFRESH)
        if typing_due:
            try:
                self.bot.call("sendChatAction", chat_id=self.owner, action="typing")
                self.typed_at = now
            except (OSError, RuntimeError, ValueError, KeyError):
                self.typing = False
            return "sendChatAction"
        if draft_due:
            try:
                self.bot.call("sendMessageDraft", chat_id=self.owner, draft_id=self.draft, text=text)
                self.shown, self.shown_at = text, now
            except (OSError, RuntimeError, ValueError, KeyError):
                self.drafting = False
            return "sendMessageDraft"
        return None

    def run(self):
        while not self.stop.is_set() and (self.drafting or self.typing):
            self.tick(self.clock())
            if self.stop.wait(MIN_INTERVAL):
                return
