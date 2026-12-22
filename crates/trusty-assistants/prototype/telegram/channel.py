"""One owner-only Telegram inbox per TA assistant. No owner credentials or command execution."""

import json
import secrets
import sqlite3
import time

import voice


class Channel:
    def __init__(self, db, bot, chat, username, owner, clock=time.time):
        if type(owner) is not int or owner <= 0:
            raise ValueError("Pair an owner first")
        me = bot.call("getMe")
        if not me["is_bot"] or me["username"].lower() != username.lower():
            raise ValueError("Wrong bot")
        self.bot, self.chat, self.owner, self.clock = bot, chat, owner, clock
        self.db = sqlite3.connect(db, isolation_level=None)
        self.db.executescript("""
            CREATE TABLE IF NOT EXISTS binding (bot INTEGER PRIMARY KEY, assistant TEXT UNIQUE, owner INTEGER,
                thread TEXT, cursor INTEGER DEFAULT 0, silent INTEGER DEFAULT 0);
            CREATE TABLE IF NOT EXISTS cards (bot INTEGER, token TEXT PRIMARY KEY, message INTEGER,
                payload TEXT, expires INTEGER, due INTEGER DEFAULT 0);
            CREATE TABLE IF NOT EXISTS replies (bot INTEGER, message INTEGER, thread TEXT, PRIMARY KEY(bot,message));
            CREATE TABLE IF NOT EXISTS seen (bot INTEGER, tid TEXT, turn TEXT, PRIMARY KEY(bot,tid,turn));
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

    def send(self, text, payload=None, tid=None):
        buttons, token = [], secrets.token_urlsafe(12)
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
            text=text[:3900],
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

    def notify(self, item):
        tid, turn, req = item
        text = "A decision is waiting in TA."
        if simple(req):
            text = (
                req["question"]
                + "\n"
                + req["fields"][0]["label"]
                + "\nAnswer in TA only. No direct execution."
            )
        self.send(text, {"item": item}, tid)

    def check(self):
        now = self.clock()
        self.db.execute("DELETE FROM cards WHERE expires<=? AND bot=?", (now, self.id))
        waiting = list(self.chat.waiting())
        for item in waiting:
            tid, turn, _ = item
            if self.db.execute(
                "INSERT OR IGNORE INTO seen VALUES(?,?,?)", (self.id, tid, turn)
            ).rowcount:
                self.notify(item)
        for token, raw in self.db.execute(
            "SELECT token,payload FROM cards WHERE bot=? AND due>0 AND due<=?",
            (self.id, now),
        ).fetchall():
            item = json.loads(raw)["item"]
            self.db.execute("DELETE FROM cards WHERE token=?", (token,))
            if item in waiting:
                self.notify(item)

    def converse(self, text, tid, decision=None, spoken=False):
        thread, answer = self.chat.ask(text, tid, decision)
        self.db.execute("UPDATE binding SET thread=? WHERE bot=?", (thread, self.id))
        if (
            len(answer) > 3800
            or "Pending action " in answer
            or "```ta-request" in answer
        ):
            self.send("Open TA to review the full response.", tid=thread)
            return
        self.send(answer or "Open TA to see the result.", tid=thread)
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
        if action == "later":
            self.db.execute(
                "UPDATE cards SET due=?,expires=? WHERE token=?",
                (self.clock() + 3600, self.clock() + 4500, token),
            )
        else:
            self.db.execute("DELETE FROM cards WHERE token=?", (token,))
        self.bot.call(
            "answerCallbackQuery",
            callback_query_id=cb["id"],
            text="Snoozed for one hour." if action == "later" else "Received.",
        )
        if action == "send":
            self.converse(payload["text"], payload["thread"], spoken=True)
        elif action in ("yes", "no"):
            tid, turn, req = payload["item"]
            self.converse(
                "", tid, (turn, req, "Approve" if action == "yes" else "Decline")
            )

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
            transcript = voice.transcribe(self.bot.audio(msg["voice"]))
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
                f"Connected to {self.chat.assistant}. Send text or a voice note. /new /silent /normal"
            )
        if text and not text.startswith("/"):
            self.converse(text, tid)


def simple(req):
    fields = req["fields"]
    return (
        len(fields) == 1
        and fields[0]["kind"] == "choice"
        and fields[0]["choices"] == ["Approve", "Decline"]
        and len(req["question"]) + len(fields[0]["label"]) < 1800
    )


def actions(payload):
    if "text" in payload:
        return [("Send", "send"), ("Cancel", "cancel")]
    return (
        [("Approve", "yes"), ("Decline", "no")] if simple(payload["item"][2]) else []
    ) + [("Snooze 1h", "later")]
