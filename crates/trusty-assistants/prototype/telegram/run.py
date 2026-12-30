"""Run one supervised channel worker per configured assistant, only after local pairing."""

import argparse
import fcntl
import os
from pathlib import Path
import secrets
import sys
import time

from channel import Channel
from client import Client
from setup_bot import key, verify_bot, verify_name
from transport import Chat


def updates(bot, cursor):
    return bot.call(
        "getUpdates",
        offset=cursor,
        timeout=10,
        allowed_updates=["message", "callback_query"],
    )


def pair(bot, username):
    if not sys.stdout.isatty():
        raise RuntimeError("Use an interactive terminal for pairing")
    nonce = secrets.token_urlsafe(18)
    print(
        f"Open https://t.me/{username}?start={nonce} and tap Start within five minutes.",
        flush=True,
    )
    cursor = 0
    start = time.time()
    while time.time() - start < 300:
        for item in updates(bot, cursor):
            cursor = item["update_id"] + 1
            msg = item.get("message", {})
            sender, chat = msg.get("from", {}), msg.get("chat", {})
            if (
                chat.get("type") == "private"
                and not sender.get("is_bot")
                and sender.get("id") == chat.get("id")
                and msg.get("date", 0) >= int(start)
                and not msg.get("forward_origin")
                and msg.get("text") == "/start " + nonce
            ):
                with open("/dev/tty", "r") as tty:
                    print(
                        "Confirm your Telegram user ID",
                        sender["id"],
                        "by typing it here:",
                        flush=True,
                    )
                    if tty.readline().strip() == str(sender["id"]):
                        return sender["id"], cursor
                raise RuntimeError("Pairing cancelled")
    raise RuntimeError("Pairing expired")


def run():
    parser = argparse.ArgumentParser()
    parser.add_argument("assistant")
    parser.add_argument("username")
    parser.add_argument("--pair", action="store_true")
    parser.add_argument("--link")
    args = parser.parse_args()
    verify_name(args.assistant, args.username)
    os.umask(0o077)
    base = Path.home() / "Library/Application Support/trusty-agents/telegram"
    base.mkdir(parents=True, exist_ok=True, mode=0o700)
    lock = (base / key(args.assistant)).open("a+")
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    chat = Chat(args.assistant, link=args.link)
    if args.assistant not in {
        a["id"] for a in chat.request("/api/assistants")["assistants"]
    }:
        raise SystemExit("Assistant unavailable in local TA chat")
    if sys.stdin.isatty():
        raise SystemExit("Launch through tm secrets exec --stdin")
    bot = Client(sys.stdin.readline().strip())
    me = bot.call("getMe")
    verify_bot(me, args.username, args.assistant)
    if bot.call("getWebhookInfo").get("url"):
        raise SystemExit("Webhook already active")
    db = base / "channels.sqlite"
    if args.pair:
        owner, cursor = pair(bot, me["username"])
        c = Channel(db, bot, chat, args.username, owner)
        c.db.execute(
            "UPDATE binding SET cursor=max(cursor,?) WHERE bot=?", (cursor, c.id)
        )
        print("Paired. Start the worker separately.")
        return
    import sqlite3

    if not db.is_file():
        raise SystemExit("Pair this bot first")
    with sqlite3.connect(db) as conn:
        row = conn.execute(
            "SELECT owner FROM binding WHERE assistant=? AND bot=?",
            (args.assistant, me["id"]),
        ).fetchone()
    if not row:
        raise SystemExit("Pair this bot first")
    c = Channel(db, bot, chat, args.username, row[0])
    while True:
        try:
            events = updates(bot, c.state()[1])
        except Exception:
            print("Telegram unavailable. Retrying in 30 seconds.", file=sys.stderr)
            time.sleep(30)
            if bot.proc.poll() is not None:
                raise SystemExit("Transport stopped")
            continue
        c.prune()
        for event in events:
            dispatch(c, event)


def dispatch(c, event):
    try:
        c.handle(event)
    except Exception:
        print("Update incomplete. Check TA before retrying.", file=sys.stderr)
        cb = event.get("callback_query")
        msg = (cb or event).get("message") or {}
        sender = (cb or msg).get("from") or {}
        chat = msg.get("chat") or {}
        if (
            sender.get("id") == c.owner
            and not sender.get("is_bot")
            and chat.get("id") == c.owner
            and chat.get("type") == "private"
        ):
            warning = "I couldn't confirm completion. Check TA before retrying."
            if cb:
                try:
                    c.bot.call(
                        "answerCallbackQuery",
                        callback_query_id=cb["id"],
                        text=warning,
                        show_alert=True,
                    )
                    return
                except Exception:
                    pass
            try:
                c.send(warning)
            except Exception:
                print("Could not deliver the update warning.", file=sys.stderr)


if __name__ == "__main__":
    run()
