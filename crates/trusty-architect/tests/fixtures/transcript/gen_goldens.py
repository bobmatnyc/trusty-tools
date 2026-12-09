"""Write goldens.json: what the Architect's Python transcript readers make of the fixtures here (#12277).

Run: TZ=UTC python3 -I gen_goldens.py <architect scripts dir>
It imports chat_activity, chat_turns, task_tokens and token_watch from that directory and only reads it.
Where a script inlines an expression rather than a helper, the expression is copied here with its source.
"""
import json
import os
import pathlib
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, sys.argv[1])
import chat_activity as ca  # noqa: E402
import chat_turns  # noqa: E402
import task_tokens  # noqa: E402
import token_watch  # noqa: E402

FIXTURES = ("basic.jsonl", "bad_lines.jsonl", "timestamps.jsonl")


class Capture(ca.Tail):
    """chat_activity.Tail with every framed record kept, offsets included."""

    def __init__(self, *a, **k):
        super().__init__(*a, **k)
        self.seen = []

    def _reset(self, size):
        seen = getattr(self, "seen", [])
        super()._reset(size)
        self.seen = seen

    def _ingest(self, rec, off):
        self.seen.append(off)
        super()._ingest(rec, off)


def frame(path, max_initial=ca.MAX_INITIAL):
    t = Capture(str(path), max_initial)
    t.refresh()
    return t


def counts(data):
    """token_watch.py Scan.read_file lines 425-433: non-blank lines and the ones json refuses."""
    lines = errors = 0
    for raw in data[: data.rfind(b"\n") + 1].splitlines():
        if not raw.strip():
            continue
        lines += 1
        try:
            json.loads(raw)
        except ValueError:
            errors += 1
    return lines, errors


def record(rec, off, tools, prompts):
    msg = rec.get("message") if isinstance(rec.get("message"), dict) else {}
    content = msg.get("content")
    u = msg.get("usage")
    ts = rec.get("timestamp")
    return {
        "off": off,
        "type": rec.get("type") if isinstance(rec.get("type"), str) else None,
        "sidechain": bool(rec.get("isSidechain")),
        "meta": bool(rec.get("isMeta")),
        "timestamp": ts if isinstance(ts, str) else "",
        "secs": token_watch.parse_ts(ts) if isinstance(ts, str) else None,
        "epoch": task_tokens.epoch(ts),
        "text": ca._text(content),
        # chat_activity.py line 235 / chat_turns.py line 154
        "tool_result": isinstance(content, list) and any(
            isinstance(b, dict) and b.get("type") == "tool_result" for b in content),
        "tool_result_ids": [b.get("tool_use_id") for b in content if isinstance(b, dict)
                            and b.get("type") == "tool_result"] if isinstance(content, list) else [],
        # token_watch.py line 306 / task_tokens.py line 228
        "message_id": msg.get("id") or rec.get("uuid") or None,
        "usage": list(task_tokens.usage_counts(u)) if isinstance(u, dict) else None,
        "model": msg.get("model"), "role": msg.get("role"), "stop_reason": msg.get("stop_reason"),
        "uuid": rec.get("uuid"), "subtype": rec.get("subtype"),
        "tools": tools.get(off), "prompt": off in prompts,
    }


def fixture(name):
    path = HERE / name
    data = path.read_bytes()
    t = frame(path)
    tools = {}
    for ev in t.events:
        if ev["k"] == "tool":
            tools.setdefault(ev["off"], []).append([ev["id"], ev["name"]])
    conv = chat_turns.ConvTail(str(path))
    conv.refresh()
    prompts = {x["off"] for x in conv.turns if not x["mid"]}
    lines, errors = counts(data)
    recs = []
    for off in t.seen:
        nl = data.index(b"\n", off)
        recs.append(record(json.loads(data[off:nl]), off, tools, prompts))
    return {"consumed": t.off, "lines": lines, "bad": errors, "records": recs}


def tails():
    """Cut starts, an append that completes a half-written line, and a replaced file."""
    basic = (HERE / "basic.jsonl").read_bytes()
    out = {"cut": {}}
    for k in (300, 1000, len(basic)):
        t = frame(HERE / "basic.jsonl", k)
        out["cut"][str(k)] = {"offsets": t.seen, "offset": t.off}
    with tempfile.TemporaryDirectory() as d:
        p = os.path.join(d, "t.jsonl")
        half = basic.index(b"\n", 500) + 40
        with open(p, "wb") as f:
            f.write(basic[:half])
        t = Capture(p, ca.MAX_INITIAL)
        steps = []
        t.refresh()
        steps.append({"offsets": t.seen, "offset": t.off})
        t.seen = []
        with open(p, "ab") as f:
            f.write(basic[half:])
        t.refresh()
        steps.append({"offsets": t.seen, "offset": t.off})
        t.seen = []
        os.replace(_write(d, basic[:400]), p)
        t.refresh()
        steps.append({"offsets": t.seen, "offset": t.off})
        out["append"] = {"half": half, "replaced": 400, "steps": steps}
    return out


def _write(d, data):
    q = os.path.join(d, "new.jsonl")
    with open(q, "wb") as f:
        f.write(data)
    return q


goldens = {"fixtures": {n: fixture(n) for n in FIXTURES}, "tail": tails()}
(HERE / "goldens.json").write_text(json.dumps(goldens, indent=1, sort_keys=True) + "\n")
