"""Writes goldens.json: the Architect chat_*.py scripts' answers on synthetic input (W1c parity corpus).

Run from the repository root (read-only use of the Architect checkout's scripts dir):
  python3 -I crates/trusty-architect/tests/fixtures/chat/gen_goldens.py --scrub-pattern <regex> <architect>/scripts
  or: ARCHITECT_GOLDENS_SCRUB_PATTERN=<regex> python3 -I .../gen_goldens.py <architect>/scripts
<regex> matches the owner name the scripts hard-code (a default `by=`, the mid-turn source and label). It is not
stored here, so the script refuses to run without it; every whole-word match in the goldens, in any case, becomes
OWNER ("owner" for a lower-case match).

Seams pinned here, mirrored by tests/chat_parity.rs:
  time        every gmtime() is 2026-01-02T03:04:05Z
  randomness  one byte counter from 0x10 feeds secrets.token_bytes and secrets.choice (rejection at 238)
  redact      chat_activity.redact is the identity (the redactor is out of the W1c slice)
Paths under the temporary chat dir are written as <D>.
"""
import argparse
import io
import json
import os
import re
import sys
import tempfile
import time

# #12280: the owner's name is never written in this file; the caller supplies the pattern that matches it.
SCRUB_ENV = "ARCHITECT_GOLDENS_SCRUB_PATTERN"
OWNER = "Owner"


def parse_args(argv):
    ap = argparse.ArgumentParser(description="Write goldens.json from the Architect checkout's scripts dir.")
    ap.add_argument("scripts", help="path to <architect>/scripts")
    ap.add_argument("--scrub-pattern", default=os.environ.get(SCRUB_ENV, ""),
                    help=f"regex for the owner name the scripts hard-code (default: ${SCRUB_ENV})")
    a = ap.parse_args(argv)
    if not a.scrub_pattern.strip():
        ap.error(f"no scrub pattern: pass --scrub-pattern or set {SCRUB_ENV}; "
                 "without one the owner's real name would be written into goldens.json")
    try:
        re.compile(a.scrub_pattern)
    except re.error as e:
        ap.error(f"--scrub-pattern is not a valid regex: {e}")
    return a


ARGS = parse_args(sys.argv[1:])
# Case-insensitive: chat_turns.classify returns the name lower-cased as the mid-turn source and as-is as its label.
HARD_CODED = re.compile(r"\b(?:" + ARGS.scrub_pattern + r")\b", re.IGNORECASE)


def _owner(m):
    return OWNER.lower() if m.group(0).islower() else OWNER


def scrub(v):
    """v with every whole-word match of the hard-coded owner name replaced by OWNER (lower-case for a lower-case
    match), keys included."""
    if isinstance(v, str):
        return HARD_CODED.sub(_owner, v)
    if isinstance(v, list):
        return [scrub(x) for x in v]
    if isinstance(v, dict):
        return {scrub(k): scrub(x) for k, x in v.items()}
    return v


sys.path.insert(0, os.path.abspath(ARGS.scripts))
sys.dont_write_bytecode = True

import secrets  # noqa: E402

_ctr = [0]


def _next():
    b = (0x10 + _ctr[0]) % 256
    _ctr[0] += 1
    return b


def _token_bytes(n=None):
    return bytes(_next() for _ in range(32 if n is None else n))


def _choice(seq):
    while True:
        b = _next()
        if b < 256 // len(seq) * len(seq):
            return seq[b % len(seq)]


secrets.token_bytes = _token_bytes
secrets.choice = _choice
FIXED = time.struct_time((2026, 1, 2, 3, 4, 5, 4, 2, 0))


class _Time:
    strftime = staticmethod(time.strftime)

    @staticmethod
    def gmtime(*_):
        return FIXED


import chat_activity as ca  # noqa: E402

ca.redact = lambda s: str(s or "")

import chat_blobs as cb  # noqa: E402
import chat_files as cf  # noqa: E402
import chat_store as cs  # noqa: E402
import chat_thr as thr  # noqa: E402
import chat_thread as ct  # noqa: E402
import chat_tree  # noqa: E402
import chat_turns as turns  # noqa: E402

cs.time = _Time
thr.time = _Time
OUT = {}
D = tempfile.mkdtemp(prefix="chatgold")


def norm(v):
    return json.loads(json.dumps(v, ensure_ascii=False).replace(os.path.realpath(D), "<D>").replace(D, "<D>"))


def err(f, *a, **k):
    try:
        return {"ok": norm(f(*a, **k))}
    except ValueError as e:
        return {"err": type(e).__name__, "msg": str(e)}


# ---- store ----
IDS = ["T99", "ai-T08", "x", "-a", "a" * 32, "a" * 33, "T99\n", "T 9", "Té", ""]
TARGETS = ["tm-api", "a.b-c_d", "", "x" * 64, "x" * 65, "bad name", "ok\n"]
OUT["thread_ids"] = [bool(cs.THREAD_RE.match(s)) for s in IDS]
OUT["targets"] = [bool(cs.TARGET_RE.match(s)) for s in TARGETS]
OUT["token_ok"] = [cs.token_ok(h, t) for h, t in [("Bearer abc", "abc"), ("Bearer  abc ", "abc"), ("bearer abc", "abc"),
                                                    ("Bearer abd", "abc"), ("Bearer ", ""), (None, "abc")]]
sd = os.path.join(D, "store")
# Code points, not the string: a 43-char base64url literal reads as a key to secret scanners.
OUT["token"] = [ord(c) for c in cs.ensure_token(sd)]
OUT["token_again"] = [ord(c) for c in cs.ensure_token(sd)]
B64 = ["iVBORw0KGgo=", "QQ==", "QQ=", "QQ", "QUFB", "QUFB=", "QUE=", "QUE==", "Q", "QQ==QQ", "a b", ""]
OUT["uploads"] = [err(cs.save_upload, sd, n, b) for n, b in [("pic.png", "iVBORw0KGgo=")] +
                  [("x.gif", b) for b in B64] + [("doc.pdf", "QQ=="), ("noext", "QQ=="), ("../a b*c.JPG", "QQ==")]]
posts = [
    dict(thread="T99", text="  hello  "),
    dict(thread="T99", text="to a session", target="tm-api"),
    dict(thread="ai-T08", text="", image={"name": "s.png", "data": "QQ=="}),
    dict(thread="T99", text="with files", files=[{"blob": "b" * 64, "name": "n.txt", "size": 3, "type": "text/plain",
                                                  "kind": "text", "path": "/x/n.txt"}],
         re={"id": "b1234", "text": "quoted", "cue": "quoted", "path": "/t.jsonl", "off": 7}),
    dict(thread="bad id", text="x"),
    dict(thread="T99", text="x", target="bad name"),
    dict(thread="T99", text="   "),
    dict(thread="T99", text="y" * 8001),
    dict(thread="T99", text="ü" * 8000),
]
OUT["posts"] = [err(cs.post_chat, sd, outbox=False, **p) for p in posts]
OUT["opens"] = [err(cs.open_thread, sd, "T99"), err(cs.open_thread, sd, "D1a", "tm-x"), err(cs.open_thread, sd, "D1a")]
OUT["targets_set"] = [err(cs.set_target, sd, "main", "tm-y"), err(cs.set_target, sd, "main", None)]
OUT["models"] = [err(cs.post_model, sd, "main", "opus", "tm-y", ["opus", "sonnet"], by="owner"),
                 err(cs.post_model, sd, "main", "gpt", "tm-y", ["opus", "sonnet"])]
with open(os.path.join(sd, "messages.jsonl"), "a", encoding="utf-8") as f:
    f.write("not json\n[1, 2]\n{\"torn\": ")
OUT["read_jsonl"] = norm(cs.read_jsonl(os.path.join(sd, "messages.jsonl")))
with open(os.path.join(sd, "messages.jsonl"), encoding="utf-8") as f:
    OUT["messages_text"] = norm(f.read())

# ---- blobs ----
OUT["ctr_blobs"] = _ctr[0]
NAMES = ["a.PNG", "dir/x.pdf", "c:\\w\\r.md", "\u202eevil\u200b.txt", "  ", "", "x" * 130 + ".zip", "z.tar.gz",
         ".hidden", "a.", "noext", "s.SVG", "t.jsonl", "u\u0378v.bin", "p\ue000q.csv"]
OUT["blob_names"] = [[cb.clean_name(n), cb.type_of(n), cb.kind_of(n)] for n in NAMES]
bd = os.path.join(D, "blobs")
OUT["blob_saves"] = [err(cb.save, bd, n, io.BytesIO(data), ln) for n, data, ln in [
    ("p.png", b"\x89PNG-bytes", 10), ("p.png", b"\x89PNG-bytes", 10), ("r é.pdf", b"%PDF-1", 6),
    ("e.txt", b"", 0), ("short.txt", b"abc", 5)]]
saved = [r["ok"] for r in OUT["blob_saves"] if "ok" in r]
items = [{"blob": s["blob"], "name": s["name"]} for s in saved]
OUT["blob_resolve"] = [err(cb.resolve, bd, x) for x in [items, [], None, "x", [{"blob": "0" * 64}], [7], [{}] * 11]]
OUT["blob_read"] = [None if r is None else [r[0].hex(), r[1], r[2]] for r in
                    [cb.read(bd, s) for s in saved] + [cb.read(bd, {"blob": "0" * 64}), cb.read(bd, {"blob": "zz"})]]
OUT["wire"] = cb.wire_lines([{"blob": "h", "path": "/p", "name": "n.md", "size": 4},
                             {"blob": "h", "path": "/q", "name": "m", "size": 1, "type": "x/y"}, {"path": "/r"}, "s"])

# ---- files ----
fd = os.path.join(D, "files")
up = os.path.join(fd, "uploads")
os.makedirs(up)
for n, data in [("c010203abcdef-report.pdf", b"%PDF"), ("c010203abcdef-pic.png", b"PNG"), ("c010203abcdef-x", b"x"),
                ("c010203abcdef-r\u00e9.txt", b"t")]:
    with open(os.path.join(up, n), "wb") as f:
        f.write(data)
os.symlink(os.path.join(up, "c010203abcdef-x"), os.path.join(up, "c010203abcdef-link.txt"))
FN = ["c010203abcdef-report.pdf", "c010203abcdef-pic.png", "c010203abcdef-x", "c010203abcdef-link.txt",
      "c010203abcdef-missing.txt", "../c010203abcdef-x", "c010203abcdef-a.b.c", "c010203abcdef-r\u00e9.txt"]
OUT["file_kinds"] = [[cf.kind(n), cf.display(n)] for n in FN + ["a.TSX", "Makefile", "x.makefile", "no-dash"]]
OUT["file_resolve"] = [err(cf.resolve, fd, x) for x in [FN[:3], [FN[3]], [FN[4]], [], None, FN[:1] * 11, [5]]]
OUT["file_read"] = [None if r is None else [r[0].hex(), r[1], r[2]] for r in [cf.read(fd, n) for n in FN]]

# ---- thread ----
TX = [
    {"type": "user", "uuid": "u1", "timestamp": "2026-01-02T03:04:05Z", "message": {"content": "plain owner text"}},
    {"type": "user", "uuid": "u1", "timestamp": "dup", "message": {"content": "dup"}},
    {"type": "user", "uuid": "u2", "message": {"content": "<system-reminder>r</system-reminder>  "}},
    {"type": "user", "uuid": "u3", "isMeta": True, "message": {"content": "meta"}},
    {"type": "user", "uuid": "u4", "message": {"content": [{"type": "text", "text": "<cross-session-message from=\"/s/1\" "
                                                             "from-name=\"tm-a\">hi there</cross-session-message>"},
                                                            {"type": "text", "text": "<cross-session-message from=\"/s/2\">"
                                                             "open ended\n"}]}},
    {"type": "assistant", "uuid": "a1", "timestamp": "2026-01-02T05:06:07Z", "message": {"content": [
        {"type": "text", "text": "Done.\n```il\ngoal: G1a\ntask: ai-T08 build\npct: 45%\nnext: ship\nsuggest: a | b\nstray\n```\n"
                                 "```suggestions\n- one\n2) two\n- one\n```\ntail"},
        {"type": "text", "text": "   "},
        {"type": "tool_use", "name": "Bash", "input": {"command": "scripts/relay.sh tm-b \"say \\\"x\\\" at $N\" && "
                                                                   "scripts/relay.sh  tm-c   \"two\""}},
        {"type": "tool_use", "name": "SendMessage", "input": {"to": "/s/1", "message": "m"}},
        {"type": "tool_use", "name": "mcp__x__architect_send", "input": {"text": "t"}},
        {"type": "tool_use", "name": "Read", "input": {}}]}},
    {"type": "system", "uuid": "s1"},
    "not a dict",
]
lines = [json.dumps(r) for r in TX] + ["{bad json"]
OUT["transcript_lines"] = lines
OUT["transcript"] = norm(ct.parse_transcript(lines))
BLK = ["x\n```il\na: 1\n```\ny\n```il  \nb: 2\nc\n```", "```il\n```", "no fence", "```ilx\na: 1\n```",
       "```suggestion\n* s1\n12. s2\n123. s3\n```\n```suggestions\n\u2022 s4\n```"]
OUT["blocks_il"] = [[ct.parse_block(t), ct.parse_suggestions(t, ct.parse_block(t)), ct.strip_blocks(t)] for t in BLK]

# ---- tree ----
OUT["block_ids"] = [chat_tree.block_id(m, i, s) for m, i, s in [("r1", 0, "x"), ("ru", 3, "y" * 60), ("", 0, "")]]
OUT["is_bid"] = [bool(chat_tree.BID.match(s)) for s in ["b12ab", "b12lb", "b1234\n", "B1234", "b123"]]
OUT["quote_cue"] = [[chat_tree.quote(s), chat_tree.cue(s)] for s in ["  short  ", "w " * 700, " ".join(str(i) for i in range(13))]]
OUT["in_context"] = [chat_tree.in_context(r, p, b) for r, p, b in [
    ({"path": "/t", "off": 5}, "/t", 3), ({"path": "/t", "off": 5}, "/t", 5), ({"path": "/t", "off": 5}, "/u", None),
    ({"path": "/t"}, "/t", None), (None, "/t", None), ({"path": "/t", "off": "9"}, "/t", None)]]
OUT["re_body"] = [chat_tree.re_body({"id": "b1", "cue": "c", "text": "l1\nl2"}, t, k) for t, k in [("ans", True), ("ans", False), ("", False)]]

# ---- thr ----
OUT["ctr_thr"] = _ctr[0]
TIDS = ["main", "THR-ab12", "THR-ablo", "THR-ab12\n", "ai-T08", "ai-D1a", "ar-A00", "T99", "P01", "S0a", "MB1430", "B12ab", "MBzz00", "x"]
OUT["thr_kinds"] = [[thr.kind_of(t), thr.group_of(t), thr.is_thr(t)] for t in TIDS]
OUT["thr_names_clean"] = [err(thr.clean_name, n) for n in ["  a\tb\nc  ", "\x1b[0mx\u202e\u200dy", "", " \u2028 ", "x" * 81, 5]]
td = os.path.join(D, "thr")
c1 = thr.create(td, "tm-a", ["THR-ghij"])
OUT["thr_create"] = norm(c1)
OUT["thr_create_bad"] = err(thr.create, td, "bad name", [])
recs = cs.read_jsonl(os.path.join(td, "messages.jsonl"))[0]
OUT["thr_rename"] = [err(thr.rename, td, c1["thread"], "  New  name ", recs, by="owner"),
                     err(thr.rename, td, "T99", "x", recs), err(thr.rename, td, c1["thread"], "", recs)]
recs = cs.read_jsonl(os.path.join(td, "messages.jsonl"))[0]
OUT["thr_records"] = recs
OUT["thr_names"] = thr.names(recs + [{"kind": "open", "thread": "THR-zzzz", "free": True},
                                     {"kind": "name", "thread": "THR-zzzz", "name": 5},
                                     {"kind": "open", "thread": "THR-yyyy"}])
OUT["thr_default_name"] = thr.default_name(0)
with open(os.path.join(td, "messages.jsonl"), encoding="utf-8") as f:
    OUT["thr_text"] = f.read()

# ---- turns ----
CLS = [
    ("x <task-notification>y</task-notification>", {}, False), ("peer", {"origin": {"kind": "peer"}}, False),
    ("<cross-session-message from-name=\"tm-q\">b</cross-session-message>", {}, False), ("a [OUTSIDE MCP] b", {}, False),
    ("[Owner chat T99 3:04Z] hi", {}, False), ("[Owner chat THR-ab12 13:04Z re b12ab] hi", {}, False),
    ("[Owner chat T99 123:04Z] hi", {}, False), ("[tm-x Architect 3:04Z] go", {}, False),
    ("[NotArchitect 3:04Z] go", {}, False), ("[x Codex y] z", {}, False), ("[xCodex] z", {}, False),
    ("[poll 1] p", {}, False), ("[tm-api.x] m", {}, False), ("[tm-] m", {}, False),
    ("Resume from the Architect IL now", {}, False), ("Resume from the fleet Architect handoff", {}, False),
    ("Resume from the Architect ILX", {}, False), ("s", {"turnOrigin": "scheduled"}, False),
    ("s", {"wakeupSource": "cron"}, False), ("s", {"turnOrigin": "system"}, False), ("s", {"isCompactSummary": True}, False),
    ("PreToolUse: x", {}, False), ("<command-name>/clear</command-name>", {}, False), ("<local-command-stdout>o", {}, False),
    ("<bash-input>ls</bash-input>", {}, False), ("<system-reminder>only</system-reminder>", {}, False),
    ("mid", {}, True), ("app", {"queueSkipSlashCommands": True}, False), ("term", {}, False),
    ("x", {"commandMode": "task-notification"}, False)]
OUT["classify"] = [list(turns.classify(t, r, m)) for t, r, m in CLS]
OUT["classify_cases"] = [[t, r, m] for t, r, m in CLS]
CONV = [
    {"type": "user", "uuid": "c1", "timestamp": "2026-01-02T03:00:00Z", "message": {"content": "[Owner chat T99 3:00Z re b12ab] hello T99 ai-T08"}},
    {"type": "assistant", "timestamp": "2026-01-02T03:00:05Z", "message": {"content": [
        {"type": "text", "text": "First para.\n\n- item\n\n```il\ntask: ai-T08\nsuggest: s1\n```"},
        {"type": "tool_use", "id": "tu1", "name": "Bash", "input": {"command": "ls"}}]}},
    {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "tu1", "content": "ok"}]}},
    {"type": "assistant", "timestamp": "2026-01-02T03:00:09Z", "message": {"content": [
        {"type": "text", "text": "First para.\n\n- item"}, {"type": "text", "text": "Second.\n\nDashboard: local"}]}},
    {"type": "system", "subtype": "turn_duration"},
    {"type": "attachment", "attachment": {"type": "queued_command", "prompt": "queued words"}},
    {"type": "user", "uuid": "c3", "message": {"content": [{"type": "text", "text": "<task-notification><summary>Agent   done <b>x</b></summary></task-notification>"},
                                                         {"type": "image"}]}},
    {"type": "user", "uuid": "c4", "isSidechain": True, "message": {"content": "side"}},
    {"type": "system", "subtype": "compact_boundary"},
    {"type": "user", "uuid": "c5", "message": {"content": "<command-name>/clear</command-name>"}},
    {"type": "user", "uuid": "c6", "message": {"content": "free name words " + "z" * 8010}},
]
tp = os.path.join(D, "conv.jsonl")
with open(tp, "w", encoding="utf-8") as f:
    for r in CONV:
        f.write(json.dumps(r) + "\n")
    f.write("{bad\n")
OUT["conv_records"] = CONV
tail = turns.ConvTail(tp)
tail.refresh()
OUT["conv_turns"] = [{k: v for k, v in t.items() if not k.startswith("_")} for t in tail.turns]
OUT["conv_state"] = {"start": tail.start, "ended": tail.ended, "boundary": tail.boundary,
                     "open": [tail.is_open(t) for t in tail.turns]}
tt = tail.turns
OUT["mentions"] = [[turns.mentions(t, x) for x in ["T99", "ai-T08", "words", "word", "D1a", "free name"]] for t in tt]
OUT["page"] = [[[t["off"] for t in w], m] for w, m in [
    turns.page(tt, lambda t: True), turns.page(tt, lambda t: True, limit=2), turns.page(tt, lambda t: True, before=tt[2]["off"], limit=1),
    turns.page(tt, lambda t: True, frm=tt[1]["off"]), turns.page(tt, lambda t: False), turns.page(tt, lambda t: t["source"] == "system")]]
OUT["clear_name"] = [turns.clear_name(t, "2026-01-02") for t in ["2026-01-02T03:04:05Z", "2025-12-31T23:59Z", "bad", "", None]]
EV = [{"off": o, "ts": "t%d" % o, "k": k, "name": "N%d" % o, "target": "x", "id": "i%d" % o}
      for o, k in [(1, "tool"), (5, "turn"), (7, "tool"), (9, "tool"), (12, "tool")]]
OUT["calls_events"] = EV
OUT["calls"] = [turns.calls(EV, {"i7"}, lo, hi, limit) for lo, hi, limit in [(0, None, 50), (5, 10, 50), (5, 10, 1), (13, None, 50), (9, 2, 50)]]
idx = chat_tree.index(tt)
OUT["tree_index"] = {k: list(v) for k, v in idx.items()}
OUT["tree_parents"] = {str(k): v for k, v in chat_tree.parents(tt, idx).items()}
OUT["tree_parents2"] = {str(k): v for k, v in chat_tree.parents(tt, {"b12ab": (-1, "x"), "bzzzz": (9999, "y")}).items()}

for k in ("transcript", "conv_turns"):
    OUT[k] = norm(OUT[k])
OUT["conv_path"] = "<D>/conv.jsonl"
with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "goldens.json"), "w", encoding="utf-8") as f:
    json.dump(scrub(OUT), f, ensure_ascii=False, indent=1, sort_keys=True)
    f.write("\n")
