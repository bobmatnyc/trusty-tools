"""One ephemeral, rate-limited Telegram preview per private text turn."""

from collections import deque
import secrets
import threading
import time

# Never forward raw event data, assistant narration, arguments, identifiers or results.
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
_STAGES = {
    "dispatched": "With your assistant",
    "reply_received": "Preparing reply",
    "saved": "Reply saved",
}


class Timeline:
    def __init__(self):
        self.status = "Request received"
        self.recent = deque(maxlen=3)
        self.models = self.tools = 0

    def receive(self, kind, data):
        if not isinstance(data, dict):
            return
        state = data.get("state")
        if not isinstance(state, str):
            return
        if kind == "progress":
            self.status = _STAGES.get(state, self.status)
            return
        if kind not in ("inference", "tool") or state not in (
            "running",
            "done",
            "failed",
        ):
            return
        if kind == "inference":
            label = "Model call"
        else:
            name = data.get("name")
            key = name.rsplit("__", 1)[-1] if isinstance(name, str) else ""
            label = _TOOLS.get(key, "Tool call")
        if state == "running":
            self.status = label + " in progress"
            return
        if kind == "inference":
            self.models += 1
        else:
            self.tools += 1
        mark = "✓ " if state == "done" else "× "
        self.recent.append(mark + label)
        self.status = "Working"

    def render(self, elapsed):
        lines = [f"⚙ {self.status} · {int(elapsed)}s", *self.recent]
        if self.models + self.tools > 3:
            lines.append(f"Model calls: {self.models} · Tool calls: {self.tools}")
        return "\n".join(lines)


class Preview:
    """Serialize previews with the final send. The Rust bridge bounds each status RPC."""

    def __init__(self, bot, owner):
        self.bot, self.owner = bot, owner
        self.draft = secrets.randbelow(2147483647) + 1
        self.timeline = Timeline()
        self.stop = threading.Event()
        self.lock = threading.Lock()
        self.worker = threading.Thread(target=self.run, daemon=True)

    def __enter__(self):
        self.worker.start()
        return self.receive

    def __exit__(self, *exc):
        self.stop.set()
        self.worker.join()

    def receive(self, kind, data):
        with self.lock:
            self.timeline.receive(kind, data)

    def run(self):
        start = time.monotonic()
        typing = False
        while not self.stop.is_set():
            with self.lock:
                text = self.timeline.render(time.monotonic() - start)
            try:
                if typing:
                    self.bot.call("sendChatAction", chat_id=self.owner, action="typing")
                else:
                    self.bot.call(
                        "sendMessageDraft",
                        chat_id=self.owner,
                        draft_id=self.draft,
                        text=text,
                    )
            except (OSError, RuntimeError, ValueError, KeyError):
                if typing:
                    return
                typing = True
                continue
            if self.stop.wait(4 if typing else 1.25):
                return
