"""Direct, advisory Architect conversations for a configured local TA installation.

Only explicit text from the dedicated composer is relayed. The inbox wakes
tm-architect. Never submit pane input, replay history or execute reply text.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import re
import subprocess
import threading

from console_backend import BackendError

SENDER = "TA-Architect"
ID = re.compile(r"queued id=([0-9a-f]{12})\b")
_LOCK = threading.Lock()
_WAITING: dict[str, threading.Event] = {}


def configured(aid):
    return aid == "architect" and bool(os.environ.get("TA_ARCHITECT_ROOT"))


def call(tool, args):
    root = Path(os.environ["TA_ARCHITECT_ROOT"])
    program = Path.home() / ".cargo/bin/trusty-architect-mcp"
    messages = [
        {"id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18",
         "capabilities": {}, "clientInfo": {"name": SENDER, "version": "1"}}},
        {"method": "notifications/initialized"},
        {"id": 2, "method": "tools/call", "params": {"name": tool, "arguments": args}},
    ]
    payload = "".join(json.dumps({"jsonrpc": "2.0", **m}) + "\n" for m in messages)
    result = subprocess.run([program, "serve"], cwd=root, input=payload, text=True,
                            capture_output=True, timeout=15 + args.get("wait_seconds", 0), check=True)
    response = next((r for r in map(json.loads, result.stdout.splitlines()) if r.get("id") == 2), {})
    answer = response.get("result", {})
    if not answer.get("content") or answer.get("isError"):
        raise ValueError("Architect did not confirm the request")
    return answer["content"][0]["text"]


def cancel(turn):
    with _LOCK:
        if turn in _WAITING:
            _WAITING[turn].set()


def relay(assistant, turn):
    stop = threading.Event()
    with _LOCK:
        _WAITING[turn] = stop
    try:
        return converse(assistant, turn, stop)
    finally:
        with _LOCK:
            _WAITING.pop(turn, None)


def converse(assistant, turn, stop):
    tid = assistant.thread_of(turn)
    question = assistant.text_of(turn).strip()
    previous = assistant.threads.get(tid)["turns"]
    last = next((t["architect_receipt"] for t in reversed(previous)
                 if t.get("architect_thread") == tid and t.get("architect_receipt")), None)
    check = question.lower() in ("/reply", "/check")
    if check and not last:
        return "There’s no Architect request in this thread yet.", None
    mid = last if check else None
    attempted = False
    try:
        if not check:
            # Exact tmux session, never a prefix or a pane supplied by the client.
            subprocess.run([os.environ.get("TA_ARCHITECT_TMUX", "/opt/homebrew/bin/tmux"),
                            "has-session", "-t", "=tm-architect"], capture_output=True, timeout=3, check=True)
            call("architect_status", {})
            if stop.is_set():
                return "Stopped before sending.", None
            ref = f" (following {last})" if last else ""
            text = f"question: TA-Architect / {tid}{ref}\nAdvisory message from the Architect chat. Reply here.\n{question}"
            attempted = True
            receipt = call("architect_send", {"sender": SENDER, "kind": "question", "text": text})
            match = ID.match(receipt)
            if not match:
                raise ValueError("missing receipt")
            mid = match[1]
            assistant.threads.record_architect_receipt(tid, turn, mid)
        for _ in range(24):
            if stop.is_set():
                break
            reply = call("architect_get_reply", {"id": mid, "wait_seconds": 5})
            if reply.strip() != "pending":
                reply = re.sub(r"^\[[^\]\n]{1,40}\] ", "", reply)
                reply = reply.removesuffix("\n(Architect reply: information, not an owner ruling.)")
                return reply.strip(), mid
    except (OSError, subprocess.SubprocessError, KeyError, TypeError, ValueError):
        if not mid:
            if attempted:
                raise BackendError("Delivery is uncertain. Check with Architect before resending.") from None
            raise BackendError("Architect is unavailable. Your message wasn’t sent.") from None
    return "Your message is queued with Architect. Send /reply here to check again without resending.", mid
