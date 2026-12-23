"""One owner-only Telegram inbox per TA assistant. No owner credentials or command execution."""

import json
import importlib.util
import re
import secrets
import sqlite3
import time

import voice
from setup_bot import verify_bot


# Only style simple inline spans. Never interpret assistant text as Telegram HTML.
_INLINE = re.compile(r"(?<![\\`])`([^`\n]+)`(?!`)|(?<![\\*])\*\*([^*\n]+)\*\*(?!\*)")


def telegram_text(text):
    """Return text and explicit Telegram entities, indexed in UTF-16 units."""
    if "```" in text:
        return {"text": text}
    parts, entities = [], []
    offset = start = 0
    for match in _INLINE.finditer(text):
        if len(entities) >= 100:
            break
        content = match[1] or match[2]
        if not content.strip() or (match[2] and "`" in content):
            continue
        prefix = text[start : match.start()]
        parts.extend((prefix, content))
        offset += len(prefix.encode("utf-16-le")) // 2
        length = len(content.encode("utf-16-le")) // 2
        entities.append(
            dict(type="code" if match[1] else "bold", offset=offset, length=length)
        )
        offset += length
        start = match.end()
    if not entities:
        return {"text": text}
    return {"text": "".join(parts) + text[start:], "entities": entities}


class Channel:
    def __init__(self, db, bot, chat, username, owner, clock=time.time):
        if type(owner) is not int or owner <= 0:
            raise ValueError("Pair an owner first")
        me = bot.call("getMe")
        verify_bot(me, username, chat.assistant)
        self.bot, self.chat, self.owner, self.clock = bot, chat, owner, clock
        self.db = sqlite3.connect(db, isolation_level=None)
        self.db.executescript("""
            PRAGMA secure_delete=ON;
            CREATE TABLE IF NOT EXISTS binding (bot INTEGER PRIMARY KEY, assistant TEXT UNIQUE, owner INTEGER,
                thread TEXT, cursor INTEGER DEFAULT 0, silent INTEGER DEFAULT 0);
            CREATE TABLE IF NOT EXISTS cards (bot INTEGER, token TEXT PRIMARY KEY, message INTEGER,
                payload TEXT, expires INTEGER, due INTEGER DEFAULT 0);
            CREATE TABLE IF NOT EXISTS replies (bot INTEGER, message INTEGER, thread TEXT, PRIMARY KEY(bot,message));

        """)
        self.id = me["id"]
        self.db.execute(
            "INSERT OR IGNORE INTO binding(bot,assistant,owner) VALUES(?,?,?)",
            (self.id, chat.assistant, owner),
        )
        if self.db.execute(
            "SELECT assistant,owner FROM binding WHERE bot=?", (self.id,)
        ).fetchone() != (chat.assistant, owner):
            self.db.close()
            raise ValueError("Bot or assistant already paired differently")

    def state(self):
        return self.db.execute(
            "SELECT thread,cursor,silent FROM binding WHERE bot=?", (self.id,)
        ).fetchone()

    def send(self, text, payload=None, tid=None, *, formatted=False):
        buttons, token = [], secrets.token_urlsafe(12)
        if payload and not actions(payload):
            raise ValueError("Unsupported card")
        if payload:
            buttons.append(
                [
                    {"text": title, "callback_data": token + ":" + code}
                    for title, code in actions(payload)
                ]
            )
        if self.chat.link and tid:
            buttons.append(
                [
                    {
                        "text": "Open in TA",
                        "url": f"{self.chat.link}#thread/{self.chat.assistant}/{tid}",
                    }
                ]
            )
        kwargs = {"reply_markup": {"inline_keyboard": buttons}} if buttons else {}
        msg = self.bot.call(
            "sendMessage",
            chat_id=self.owner,
            **(telegram_text(text[:3900]) if formatted else {"text": text[:3900]}),
            protect_content=True,
            disable_notification=bool(self.state()[2]),
            link_preview_options={"is_disabled": True},
            **kwargs,
        )
        if tid:
            self.db.execute(
                "INSERT OR REPLACE INTO replies VALUES(?,?,?)",
                (self.id, msg["message_id"], tid),
            )
            self.db.execute(
                "DELETE FROM replies WHERE bot=? AND message NOT IN (SELECT message FROM replies WHERE bot=? ORDER BY message DESC LIMIT 500)",
                (self.id, self.id),
            )
        if payload:
            self.db.execute(
                "INSERT INTO cards(bot,token,message,payload,expires) VALUES(?,?,?,?,?)",
                (
                    self.id,
                    token,
                    msg["message_id"],
                    json.dumps(payload),
                    self.clock() + 900,
                ),
            )

    def prune(self):
        self.db.execute(
            "DELETE FROM cards WHERE bot=? AND expires<=?", (self.id, self.clock())
        )

    def converse(self, text, tid, spoken=False):
        thread, answer = self.chat.ask(text, tid)
        self.db.execute("UPDATE binding SET thread=? WHERE bot=?", (thread, self.id))
        if (
            len(answer) > 3800
            or "Pending action " in answer
            or "```ta-request" in answer
        ):
            self.send("Open TA to review the full response.", tid=thread)
            return
        self.send(answer or "Open TA to see the result.", tid=thread, formatted=True)
        if spoken and answer:
            try:
                self.bot.speak(self.owner, answer)
            except Exception:
                self.send("The text reply is above. Audio was unavailable.")

    def callback(self, cb, msg):
        token, _, action = cb["data"].partition(":")
        row = self.db.execute(
            "SELECT payload FROM cards WHERE bot=? AND token=? AND message=? AND expires>? AND due=0",
            (self.id, token, msg["message_id"], self.clock()),
        ).fetchone()
        payload = json.loads(row[0]) if row else {}
        if not row or action not in dict(actions(payload)).values():
            self.bot.call(
                "answerCallbackQuery",
                callback_query_id=cb["id"],
                text="Expired or already handled.",
            )
            return
        if action == "send":
            # Reserve before submitting. An ambiguous failure must never replay.
            claimed = self.db.execute(
                "UPDATE cards SET due=-1 WHERE bot=? AND token=? AND due=0",
                (self.id, token),
            ).rowcount
            if not claimed:
                return
            self.converse(payload["text"], payload["thread"], spoken=True)
        self.db.execute("DELETE FROM cards WHERE bot=? AND token=?", (self.id, token))
        try:
            self.bot.call(
                "answerCallbackQuery",
                callback_query_id=cb["id"],
                text="Submitted." if action == "send" else "Cancelled.",
            )
        except Exception:
            # The reply was already delivered. Expired UI acknowledgements are harmless.
            pass

    def handle(self, update):
        # One serial consumer per bot. Claim before side effects, even across restarts.
        if not self.db.execute(
            "UPDATE binding SET cursor=? WHERE bot=? AND cursor<=?",
            (update["update_id"] + 1, self.id, update["update_id"]),
        ).rowcount:
            return
        cb = update.get("callback_query")
        msg = (cb or update).get("message") or {}
        source, dest = (cb or msg).get("from", {}), msg.get("chat", {})
        if (
            source.get("is_bot")
            or source.get("id") != self.owner
            or dest.get("type") != "private"
            or dest.get("id") != self.owner
        ):
            return
        if cb:
            return self.callback(cb, msg)
        if msg.get("forward_origin") or msg.get("via_bot"):
            return
        text, tid = msg.get("text", "").strip(), self.state()[0]
        if msg.get("reply_to_message"):
            source_id = msg["reply_to_message"]["message_id"]
            origin = self.db.execute(
                "SELECT thread FROM replies WHERE bot=? AND message=?",
                (self.id, source_id),
            ).fetchone()
            if not origin:
                return self.send(
                    "I can’t match that reply to a TA thread. Send a new message instead."
                )
            tid = origin[0]
        if "voice" in msg:
            if importlib.util.find_spec("faster_whisper") is None:
                return self.send(
                    "I can’t read voice notes right now. Please send text instead."
                )
            try:
                transcript = voice.transcribe(self.bot.audio(msg["voice"]))
            except (ImportError, OSError, RuntimeError, ValueError):
                return self.send(
                    "I can’t read voice notes right now. Please send text instead."
                )
            return self.send(
                "Send this transcript to TA?\n\n" + transcript,
                {"text": transcript, "thread": tid},
            )
        if text in ("/silent", "/normal"):
            self.db.execute(
                "UPDATE binding SET silent=? WHERE bot=?", (text == "/silent", self.id)
            )
            return self.send(
                "Silent alerts on." if text == "/silent" else "Normal alerts on."
            )
        if text == "/new":
            self.db.execute("UPDATE binding SET thread=NULL WHERE bot=?", (self.id,))
            self.db.execute(
                "DELETE FROM cards WHERE bot=? AND payload LIKE '%\"thread\":%'",
                (self.id,),
            )
            return self.send("Your next message starts a new thread.")
        if text == "/start":
            return self.send(
                f"Connected to {self.chat.assistant}. Send a text message. /new /silent /normal"
            )
        if text and not text.startswith("/"):
            self.converse(text, tid)


def actions(payload):
    # Never accept legacy decision buttons. Owner requests stay in Trusty.
    if set(payload) == {"text", "thread"}:
        return [("Send", "send"), ("Cancel", "cancel")]
    return []
