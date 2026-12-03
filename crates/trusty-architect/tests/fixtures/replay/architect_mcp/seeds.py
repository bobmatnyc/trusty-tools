"""Builds the synthetic seed inboxes and stdin files for the architect_mcp recordings (#12300 W4c).

Run: python3 -I seeds.py <out dir>; prints the five queued message ids. Every sender, text and id is made up.
"""
import hashlib
import json
import os
import shutil
import sys

B = sys.argv[1]
shutil.rmtree(B, ignore_errors=True)


def dump(o):
    return json.dumps(o, ensure_ascii=False)


def mid(line):
    return hashlib.sha1(line.encode()).hexdigest()[:12]


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="") as f:
        f.write(text)


msgs = [
    {"ts": "2026-11-27T10:00:00Z", "session": "mcp:codex", "kind": "decision", "source": "mcp",
     "sender": "codex", "nonce": "0000000a", "text": "Which   branch\tshould the release use?"},
    {"ts": "2026-11-27T12:50:00Z", "session": "mcp:pm-proj-01", "kind": "fyi", "source": "mcp",
     "sender": "pm-proj-01", "nonce": "0000000b", "text": "build is green on main " + "x" * 90},
    {"ts": "2026-11-27T11:00:00Z", "session": "pm-proj-02", "kind": "head", "head": "abcdef1234567",
     "text": "a PM message, not MCP"},
    {"ts": "2026-11-27T12:00:00Z", "session": "mcp:script-a", "kind": "blocker", "source": "mcp",
     "sender": "script-a", "nonce": "0000000c", "text": "blocked on the fixture"},
    {"ts": "not a time", "session": "mcp:legacy", "kind": "fyi", "nonce": "0000000d", "text": "queued before the body store"},
]
lines = [dump(m) for m in msgs]
ids = [mid(l) for l in lines]
queue = "\n".join(lines) + "\nnot json\n"
bodies = "\n".join(dump(b) for b in [
    {"id": ids[0], "ts": msgs[0]["ts"], "sender": "codex", "kind": "question", "text": msgs[0]["text"] + "\nsecond line of the full body"},
    {"id": ids[1], "ts": msgs[1]["ts"], "sender": "pm-proj-01", "kind": "fyi", "text": msgs[1]["text"]},
    {"id": ids[3], "ts": msgs[3]["ts"], "sender": "script-a", "kind": "blocker", "text": msgs[3]["text"]},
    ["not", "a", "row"],
]) + "\n"
acks = dump({"ts": "2026-11-27T12:55:00Z", "id": ids[3], "outcome": "no-reply-needed: seen"}) + "\n"
replies = "\n".join([
    dump({"ts": "2026-11-27T12:58:00Z", "id": ids[3], "from": "architect", "text": "The fixture is fixed; rerun the suite."}),
    "{bad",
    dump({"ts": "2026-11-27T12:59:00Z", "id": ids[3], "from": "architect", "text": "Second note: no further action."}),
    dump({"id": ids[0]}),
]) + "\n"

base = os.path.join(B, "full", "inbox")
write(os.path.join(base, "pm-messages.jsonl"), queue)
write(os.path.join(base, "mcp-messages.jsonl"), bodies)
write(os.path.join(base, "pm-acks.jsonl"), acks)
write(os.path.join(base, "mcp-replies.jsonl"), replies)
# A queue with no reply rows, for reply-* runs.
q = os.path.join(B, "queue", "inbox")
write(os.path.join(q, "pm-messages.jsonl"), queue)
write(os.path.join(q, "mcp-messages.jsonl"), bodies)
# The inbox is a file.
write(os.path.join(B, "inbox-file", "inbox"), "not a directory\n")
# The body store is a directory.
write(os.path.join(B, "store-dir", "inbox", "mcp-messages.jsonl", "keep"), "keeps the directory\n")
print(json.dumps(ids))

rpc = lambda i, m, p=None: dump({"jsonrpc": "2.0", "id": i, "method": m, **({"params": p} if p is not None else {})})
call = lambda i, name, a=None: rpc(i, "tools/call", {"name": name, **({"arguments": a} if a is not None else {})})
S = os.path.join(B, "stdin")
write(os.path.join(S, "handshake.jsonl"), "\n".join([
    dump({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0"}}}),
    dump({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    rpc("p-1", "ping"),
    rpc(2, "tools/list"),
]) + "\n")
write(os.path.join(S, "malformed.jsonl"), "\n".join([
    "{not json",
    "",
    "   \t ",
    "[1,2]",
    '"a string"',
    "null",
    '{"jsonrpc":"1.0","id":3,"method":"ping"}',
    '{"jsonrpc":"2.0","id":4,"method":7}',
    '{"id":5,"method":"ping"}',
    '{"jsonrpc":"2.0","method":"nope"}',
    '{"jsonrpc":"2.0","id":6.5,"method":"nope"}',
    '{"jsonrpc":"2.0","id":null,"method":"ping"}',
    '{"jsonrpc":"2.0","id":{"a":[1,"é"]},"method":"ping"}',
    '{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"zap"}}',
    '{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"architect_send","arguments":[1]}}',
    '{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":null}}',
    '{"jsonrpc":"2.0","id":10,"method":"tools/call","params":[]}',
    '{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":3.5}}',
    '{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"architect_send","arguments":0}}',
    '{"jsonrpc":"2.0","id":1e400,"method":"ping"}',
    '{"jsonrpc":"2.0","id":12345678901234567890123,"method":"ping"}',
    '{"jsonrpc":"2.0","id":NaN,"method":"ping"}',
    '{"jsonrpc":"2.0","id":-0.0,"method":"ping"}',
    '{"jsonrpc":"2.0","id":1,"id":2,"method":"ping"}',
    '{"jsonrpc":"2.0","id":13,"method":"nope","method":"ping"}',
    '\t{"jsonrpc":"2.0","id":14,"method":"ping"}\t\r',
    '{"jsonrpc":"2.0","id":15,"method":"ping"} trailing',
]) + "\n")
send = [
    call(1, "architect_send", {"text": "build is green on main", "sender": "codex"}),
    call(2, "architect_send", {"text": "which branch should I take?", "sender": "pm-proj-01", "kind": "question", "urgent": True}),
    call(3, "architect_send", {"text": "   ", "sender": "codex"}),
    call(4, "architect_send", {"text": "bell\u0007", "sender": "codex"}),
    call(5, "architect_send", {"text": "hi", "sender": "bad sender"}),
    call(6, "architect_send", {"text": "hi", "sender": "codex", "kind": "urgent"}),
    call(7, "architect_send", {"text": "hi", "sender": "codex", "urgent": "yes"}),
    call(8, "architect_send", {"text": "hi", "sender": "codex\n"}),
    call(9, "architect_send", {"text": "tab\tand newline\nok é", "sender": "a.b_c-d", "kind": "done", "urgent": False}),
    call(10, "architect_send", {"text": 7, "sender": "codex"}),
    call(11, "architect_send", {"text": "hi", "sender": "codex", "kind": None}),
    call(12, "architect_send", {"text": "x" * 4001, "sender": "codex"}),
    call(13, "architect_send", {"text": "y" * 4000, "sender": "s" * 64, "kind": "blocker"}),
    call(14, "architect_send", {"text": "hi", "sender": "s" * 65}),
    call(15, "architect_send", {"text": "hi"}),
    call(16, "architect_send", {"text": "hi", "sender": "codex", "urgent": None}),
    call(17, "architect_send", {"text": "same text", "sender": "codex"}),
]
write(os.path.join(S, "send.jsonl"), "\n".join(send) + "\n")
write(os.path.join(S, "send-one.jsonl"), call(1, "architect_send", {"text": "one message", "sender": "codex", "kind": "question"}) + "\n")
write(os.path.join(S, "get-reply.jsonl"), "\n".join([
    call(1, "architect_get_reply", {"id": ids[3]}),
    call(2, "architect_get_reply", {"id": ids[0]}),
    call(3, "architect_get_reply", {"id": ids[1]}),
    call(4, "architect_get_reply", {"id": "XYZ"}),
    call(5, "architect_get_reply", {"id": ids[1] + "\n"}),
    call(6, "architect_get_reply", {"id": ids[1], "wait_seconds": True}),
    call(7, "architect_get_reply", {"id": ids[1], "wait_seconds": -1}),
    call(8, "architect_get_reply", {"id": ids[1], "wait_seconds": "5"}),
    call(9, "architect_get_reply", {"id": ids[1], "wait_seconds": 0.0}),
    call(10, "architect_get_reply", {"id": ids[3], "wait_seconds": 500}),
    call(11, "architect_get_reply", {"id": 12}),
    call(12, "architect_get_reply"),
]) + "\n")
write(os.path.join(S, "get-reply-nofile.jsonl"), "\n".join([
    call(1, "architect_get_reply", {"id": ids[3]}),
    call(2, "architect_get_reply", {"id": ids[1], "wait_seconds": 0}),
]) + "\n")
write(os.path.join(S, "get-reply-wait.jsonl"), call(1, "architect_get_reply", {"id": ids[1], "wait_seconds": 3}) + "\n")
write(os.path.join(S, "status.jsonl"), call(1, "architect_status") + "\n" + call(2, "architect_status", {"ignored": 1}) + "\n")
