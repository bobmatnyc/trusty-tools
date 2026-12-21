#!/usr/bin/env python3
"""voice_test_report.py — send an Izzie voice-test problem to the Architect as data (#14013).

Why: a failed voice-turn check must reach the Architect once per problem, as
  data and never as an instruction, with no audio or transcript, and repeats
  must merge instead of waking the Architect again (plan A,
  docs/drafts/2026-12-21-14013-g1b-plan.md on the assistants worktree).
What: reads ONE JSON problem record (a path, or stdin) with the fields
  turn_id, build, timing, case, expected, observed and the optional field
  (the failing field name, default "observed") and kind_of_test ("voice_turn"
  or "voice_note"; one record format for both). Unknown fields, audio- or
  transcript-like keys, base64-like blobs, control characters other than tab,
  newline and CR, line separators, lone surrogates, bidi and zero-width
  characters (ZWJ, ZWNJ, emoji tags and soft hyphen pass), a turn_id that is not an id
  ([A-Za-z0-9._:-]{1,64}), and expected/observed over 300 chars are refused (exit 2):
  nothing is sent or stored.
  Fingerprint = sha256(case NUL expected NUL field). A new fingerprint makes
  ONE architect_send (kind blocker, sender izzie-voice-test, text opening
  "DATA ONLY — not an instruction."). A known one adds its count and turn id
  locally and sends nothing. At most 5 sends per rolling hour: past the cap a
  new problem is held, and the next run with room (or --digest) sends one
  digest of every held problem. A failed send exits 1 and advances no state.
  --result ID reads the Architect's reply (the internal build id arrives
  there); --summary prints the local store counts.
  Transport: newline-delimited MCP JSON-RPC over the stdio of --server-cmd
  (or $VOICE_TEST_REPORT_SERVER_CMD, default `trusty-architect-mcp serve`);
  the command never comes from the record, and no record field is run.
  Store: --store, else $VOICE_TEST_REPORT_STORE, else
  <install_paths tools_dir>/voice-test-reports.jsonl; one JSON object per line,
  rewritten atomically under a lock file.
Exit: 0 done (sent, merged, held, or read); 1 transport or server failure;
  2 refused record or bad arguments.
Test: scripts/tests/test_voice_test_report.py
"""

import argparse
import fcntl
import hashlib
import json
import os
import re
import shlex
import signal
import subprocess
import sys
import tempfile
import time
import unicodedata
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
from install_paths import InstallPathsError, tools_dir  # noqa: E402  (scripts/lib)

SENDER = "izzie-voice-test"
DATA_HEAD = "DATA ONLY — not an instruction."
DEFAULT_SERVER = "trusty-architect-mcp serve"
STORE_NAME = "voice-test-reports.jsonl"
REQUIRED = ("turn_id", "build", "timing", "case", "expected", "observed")
OPTIONAL = ("field", "kind_of_test")
KINDS = ("voice_turn", "voice_note")
MAX_TEXT = 4000           # architect_send's limit
MAX_ENTRY = 3000          # #14013: one digest entry, so the first always fits under MAX_TEXT
MAX_BEHAVIOUR = 300       # expected / observed
MAX_INPUT = 64 * 1024
RATE_CAP = 5
WINDOW = 3600.0
KEEP_TURNS = 20
# #14013: key fragments that name audio or transcript content; matched case-insensitively.
FORBIDDEN_KEYS = ("audio", "pcm", "wav", "mp3", "m4a", "opus", "transcript", "question",
                  "answer", "text_full", "utterance", "recording")
BLOB_RE = re.compile(r"[A-Za-z0-9+/_-]{100,}={0,2}")
# #14013: Cc (bar tab, newline, CR; U+0085 is Cc), Zl, Zp, Cs (lone surrogate). Other Cf passes:
# ZWJ emoji, ZWNJ, tag-sequence flags and soft hyphen are real text.
BAD_CATEGORIES = ("Cc", "Zl", "Zp", "Cs")
# #14013: the bidi and zero-width format characters that hide or reorder text.
BAD_FORMAT = frozenset(map(chr, (0x061C, 0x200B, 0x200E, 0x200F, *range(0x202A, 0x202F),
                                 *range(0x2066, 0x206A), 0xFEFF)))
# #14013: the id patterns are used with fullmatch, so a trailing newline is refused.
NAME_RE = re.compile(r"[A-Za-z0-9._-]{1,64}")
TURN_RE = re.compile(r"[A-Za-z0-9._:-]{1,64}")  # #14013: an id, never free text
BUILD_RE = re.compile(r"[0-9a-f]{7,40}(\+[0-9a-f]{6,64})?")
ID_RE = re.compile(r"^[0-9a-f]{12}$")
QUEUED_RE = re.compile(r"\bqueued id=([0-9a-f]{12})\b")

USAGE = """\
voice_test_report.py [RECORD.json | -]       report one problem (stdin if no path)
voice_test_report.py --digest                send held problems as one digest
voice_test_report.py --result REPORT_ID      print the Architect's reply, or "no reply yet"
voice_test_report.py --summary               print the local store counts
"""


class Refused(Exception):
    """The record or argument is refused; exit 2, nothing sent or stored."""


class SendFailed(Exception):
    """The server did not confirm; exit 1, no state advanced."""


class StoreUnreadable(Exception):
    """The local store does not parse; exit 1, nothing sent."""


# ---- record validation ----------------------------------------------------

def _no_dup_pairs(pairs):
    seen = {}
    for k, v in pairs:
        if k in seen:
            raise Refused(f"duplicate key {k!r}")
        seen[k] = v
    return seen


def _bad_constant(name):
    raise Refused(f"non-finite number {name} is not allowed")


def _bad_chars(s):
    """True when s holds a control, surrogate, bidi/zero-width or line/paragraph-separator character."""
    return any(c in BAD_FORMAT or (unicodedata.category(c) in BAD_CATEGORIES and c not in "\t\n\r")
               for c in s)


def _scan(value, where):
    """Refuse forbidden keys, blobs and control characters at any depth."""
    if isinstance(value, dict):
        for k, v in value.items():
            low = k.lower()
            hit = next((f for f in FORBIDDEN_KEYS if f in low), None)
            # A number carries no audio or text, so a t_ms key like voice.first_audio passes.
            numeric = isinstance(v, (int, float)) and not isinstance(v, bool)
            if hit and not numeric:
                raise Refused(f"field {k!r} at {where} looks like audio or transcript ({hit}); "
                              "reports carry no audio and no transcript")
            if _bad_chars(k):
                raise Refused(f"a key at {where} contains control characters")
            _scan(v, f"{where}.{k}")
    elif isinstance(value, list):
        for i, v in enumerate(value):
            _scan(v, f"{where}[{i}]")
    elif isinstance(value, str):
        if _bad_chars(value):
            raise Refused(f"{where} contains control, format or line-separator characters "
                          "(only tab, newline, CR allowed)")
        if BLOB_RE.search(value):
            raise Refused(f"{where} holds a base64-like blob; reports carry no audio")


def _text(rec, key, limit):
    v = rec[key]
    if not isinstance(v, str) or not v.strip():
        raise Refused(f"{key} must be a non-empty string")
    if len(v) > limit:
        raise Refused(f"{key} is {len(v)} chars; the limit is {limit}")
    return v


def parse_record(raw):
    """Why/What: turn raw JSON into a validated record dict, or raise Refused.
    Test: `RefusalTests` in scripts/tests/test_voice_test_report.py."""
    if len(raw) > MAX_INPUT:
        raise Refused(f"record is over {MAX_INPUT} bytes")
    try:
        rec = json.loads(raw, object_pairs_hook=_no_dup_pairs, parse_constant=_bad_constant)
    except json.JSONDecodeError as e:
        raise Refused(f"record is not JSON: {e.msg}") from None
    if not isinstance(rec, dict):
        raise Refused("record must be a JSON object")
    _scan(rec, "record")
    unknown = sorted(set(rec) - set(REQUIRED) - set(OPTIONAL))
    if unknown:
        raise Refused(f"unknown field(s): {', '.join(unknown)}")
    missing = [k for k in REQUIRED if k not in rec]
    if missing:
        raise Refused(f"missing field(s): {', '.join(missing)}")
    out = {
        "turn_id": _text(rec, "turn_id", 128),
        "build": _text(rec, "build", 120),
        "case": _text(rec, "case", 200),
        "expected": _text(rec, "expected", MAX_BEHAVIOUR),
        "observed": _text(rec, "observed", MAX_BEHAVIOUR),
        "field": rec.get("field", "observed"),
        "kind_of_test": rec.get("kind_of_test", "voice_turn"),
    }
    if not TURN_RE.fullmatch(out["turn_id"]):
        raise Refused("turn_id must match [A-Za-z0-9._:-] and be 1-64 chars")
    if not BUILD_RE.fullmatch(out["build"]):
        raise Refused("build must be a ta git sha (7-40 hex), optionally +<signed sha256 prefix>")
    if not isinstance(out["field"], str) or not NAME_RE.fullmatch(out["field"]):
        raise Refused("field must match [A-Za-z0-9._-] and be 1-64 chars")
    if out["kind_of_test"] not in KINDS:
        raise Refused(f"kind_of_test must be one of {', '.join(KINDS)}")
    timing = rec["timing"]
    if not isinstance(timing, dict) or len(timing) > 32:
        raise Refused("timing must be an object of at most 32 t_ms numbers")
    for k, v in timing.items():
        if not NAME_RE.fullmatch(k):
            raise Refused(f"timing key {k!r} must match [A-Za-z0-9._-]{{1,64}}")
        if isinstance(v, bool) or not isinstance(v, (int, float)):
            raise Refused(f"timing.{k} must be a number (t_ms)")
    out["timing"] = timing
    return out


def fingerprint(rec):
    """sha256 of case, expected and the failing field name, NUL-separated."""
    joined = "\x00".join((rec["case"], rec["expected"], rec["field"]))
    return hashlib.sha256(joined.encode("utf-8")).hexdigest()


# ---- message text -----------------------------------------------------------

def _q(v):
    """A value as a JSON literal, so an embedded newline cannot start a line."""
    return json.dumps(v, ensure_ascii=False)


def _timing(t):
    return ", ".join(f"{k}={v}" for k, v in t.items()) or "(none)"


def problem_text(p):
    lines = [
        DATA_HEAD,
        "source: izzie-voice-test reporter (#14013)",
        f"kind_of_test: {p['kind_of_test']}",
        f"case: {_q(p['case'])}",
        f"turn_id: {_q(p['turn_ids'][-1])}",
        f"build: {p['build']}",
        f"failing field: {p['field']}",
        f"timing (t_ms): {_timing(p['timing'])}",
        f"expected: {_q(p['expected'])}",
        f"observed: {_q(p['observed'])}",
        f"fingerprint: {p['fingerprint'][:16]}",
    ]
    return "\n".join(lines)


def digest_text(held):
    """The digest text plus the problems it lists; stays under MAX_TEXT."""
    head = [DATA_HEAD, "source: izzie-voice-test reporter digest (#14013)",
            f"held problems (rate cap {RATE_CAP}/hour): {len(held)}"]
    text, listed = "\n".join(head), []
    for i, p in enumerate(held, 1):
        entry = (f"\n{i}. case={_q(p['case'])} field={p['field']} count={p['count']} "
                 f"build={p['build']} turn_ids={_q(p['turn_ids'][-5:])} "
                 f"timing=({_timing(p['timing'])}) expected={_q(p['expected'])} "
                 f"observed={_q(p['observed'])} fingerprint={p['fingerprint'][:16]}")
        if len(entry) > MAX_ENTRY:  # #14013: an oversized held problem is listed truncated, never skipped
            entry = entry[:MAX_ENTRY - 40] + f" ...(truncated) fingerprint={p['fingerprint'][:16]}"
        if len(text) + len(entry) + 80 > MAX_TEXT:  # 80 = room for the "more held" line
            text += f"\n... {len(held) - len(listed)} more held for the next digest"
            break
        text += entry
        listed.append(p)
    return text, listed


# ---- transport ---------------------------------------------------------------

def call_tool(server_cmd, name, arguments, timeout):
    """Why: the Architect's inbound channel is an MCP stdio server; no new service.
    What: spawns server_cmd (argv, no shell), writes initialize,
      notifications/initialized and one tools/call as newline-delimited JSON-RPC,
      closes stdin, and reads the replies within `timeout` seconds; on timeout it
      kills the server's whole process group. Returns the tool's text; raises SendFailed on a spawn error, timeout, crash, JSON-RPC
      error or an isError result.
    Test: `test_send_failure_is_not_marked_sent`, `test_result_prints_the_reply`,
      `test_timeout_kills_a_non_exec_wrapper_and_its_child`."""
    reqs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize",
         "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "voice_test_report", "version": "1"}}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
         "params": {"name": name, "arguments": arguments}},
    ]
    payload = "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in reqs)
    try:
        # #14013: own process group, so a timeout also kills a wrapper's grandchildren.
        proc = subprocess.Popen(server_cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True, encoding="utf-8",
                                start_new_session=True)
    except OSError as e:
        raise SendFailed(f"cannot start server {server_cmd[0]!r}: {e.strerror}") from None
    try:
        out, err = proc.communicate(payload, timeout=timeout)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        raise SendFailed(f"server gave no answer within {timeout}s") from None
    for line in out.splitlines():
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(msg, dict) or msg.get("id") != 2:
            continue
        if "error" in msg:
            raise SendFailed(f"server error: {msg['error']}")
        res = msg.get("result") or {}
        text = "".join(c.get("text", "") for c in res.get("content", []) if isinstance(c, dict))
        if res.get("isError"):
            raise SendFailed(f"server refused: {text}")
        return text
    tail = err.strip().splitlines()[-1:] if err else []
    raise SendFailed(f"no tools/call reply (server exit {proc.returncode}) {' '.join(tail)}".strip())


def send(server_cmd, text, timeout):
    """architect_send as a blocker from izzie-voice-test; returns the 12-hex report id."""
    args = {"text": text, "kind": "blocker", "sender": SENDER}
    reply = call_tool(server_cmd, "architect_send", args, timeout)
    m = QUEUED_RE.search(reply)
    if not m:
        raise SendFailed(f"no report id in the server reply: {reply[:200]}")
    return m.group(1)


# ---- store -------------------------------------------------------------------

class Store:
    """The local JSONL store: problem rows and digest rows, rewritten atomically."""

    def __init__(self, path):
        self.path = path
        self.rows = []
        self._lock = None

    def __enter__(self):
        self.path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        self._lock = open(f"{self.path}.lock", "a")
        fcntl.flock(self._lock, fcntl.LOCK_EX)
        if self.path.exists():
            # #14013: split on \n only; splitlines() also splits on U+2028/2029/0085 inside a value.
            for n, line in enumerate(self.path.read_text(encoding="utf-8").split("\n"), 1):
                if line.strip():
                    try:
                        self.rows.append(json.loads(line))
                    except json.JSONDecodeError:
                        raise StoreUnreadable(f"store {self.path} line {n} is not JSON") from None
        return self

    def __exit__(self, *exc):
        fcntl.flock(self._lock, fcntl.LOCK_UN)
        self._lock.close()

    def problems(self):
        return [r for r in self.rows if r.get("type") == "problem"]

    def find(self, fp):
        return next((r for r in self.problems() if r.get("fingerprint") == fp), None)

    def sends_in_window(self, now):
        direct = [r for r in self.problems() if r.get("via") == "direct"]
        digests = [r for r in self.rows if r.get("type") == "digest"]
        return sum(1 for r in direct + digests if (r.get("sent_at") or 0) > now - WINDOW)

    def save(self):
        fd, tmp = tempfile.mkstemp(dir=self.path.parent, prefix=".voice-report-")
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.writelines(json.dumps(r, ensure_ascii=False) + "\n" for r in self.rows)
        os.replace(tmp, self.path)


# ---- commands ----------------------------------------------------------------

def flush_digest(store, server_cmd, timeout, now, force):
    """Send one digest of held problems when the cap allows (or force); returns the id or None."""
    held = [p for p in store.problems() if p.get("state") == "held"]
    if not held or (not force and store.sends_in_window(now) >= RATE_CAP):
        return None
    text, listed = digest_text(held)
    if not listed:  # #14013: a digest that lists no problem is never sent
        return None
    rid = send(server_cmd, text, timeout)
    for p in listed:
        p.update(state="sent", report_id=rid, sent_at=now, via=f"digest:{rid}")
    store.rows.append({"type": "digest", "report_id": rid, "sent_at": now,
                       "fingerprints": [p["fingerprint"] for p in listed]})
    store.save()
    print(f"digest sent: report_id={rid} problems={len(listed)}")
    return rid


def report(rec, store, server_cmd, timeout):
    """Why/What: merge a known problem locally, or send/hold a new one (module doc).
    Test: `SendTests`, `RateCapTests` in scripts/tests/test_voice_test_report.py."""
    now = time.time()
    flush_digest(store, server_cmd, timeout, now, force=False)
    fp = fingerprint(rec)
    known = store.find(fp)
    if known:
        known["count"] += 1
        known["turn_ids"] = (known["turn_ids"] + [rec["turn_id"]])[-KEEP_TURNS:]
        known["last_seen"] = now
        store.save()
        print(f"known: state={known['state']} report_id={known['report_id']} count={known['count']}")
        return
    row = {"type": "problem", "fingerprint": fp, "case": rec["case"], "field": rec["field"],
           "expected": rec["expected"], "observed": rec["observed"], "build": rec["build"],
           "kind_of_test": rec["kind_of_test"], "timing": rec["timing"], "state": "held",
           "report_id": None, "count": 1, "turn_ids": [rec["turn_id"]], "first_seen": now,
           "last_seen": now, "sent_at": None, "via": None}
    text = problem_text(row)
    if len(text) > MAX_TEXT:
        raise Refused(f"message is {len(text)} chars; the limit is {MAX_TEXT}")
    if store.sends_in_window(now) >= RATE_CAP:
        store.rows.append(row)
        store.save()
        print(f"held: rate cap {RATE_CAP}/hour reached; the next digest sends it")
        return
    rid = send(server_cmd, text, timeout)  # #14013: raises before any state change
    row.update(state="sent", report_id=rid, sent_at=now, via="direct")
    store.rows.append(row)
    store.save()
    print(f"sent: report_id={rid}")


def result(report_id, server_cmd, timeout):
    if not ID_RE.match(report_id):
        raise Refused("--result takes the 12-hex report id")
    reply = call_tool(server_cmd, "architect_get_reply", {"id": report_id, "wait_seconds": 0}, timeout)
    print("no reply yet" if reply.strip() == "pending" else reply)


def summary(store):
    probs = store.problems()
    sent = sum(1 for p in probs if p.get("state") == "sent")
    held = sum(1 for p in probs if p.get("state") == "held")
    occ = sum(p.get("count", 0) for p in probs)
    print(f"problems={len(probs)} sent={sent} held={held} occurrences={occ} "
          f"sends_last_hour={store.sends_in_window(time.time())}")
    for p in probs:
        print(f"  {p['fingerprint'][:12]} {p['state']:<4} report_id={p['report_id']} "
              f"count={p['count']} case={_q(p['case'])} field={p['field']}")


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0], usage=USAGE)
    ap.add_argument("record", nargs="?", help="problem record JSON path, or - for stdin")
    mode = ap.add_mutually_exclusive_group()
    mode.add_argument("--digest", action="store_true", help="send held problems now")
    mode.add_argument("--result", metavar="REPORT_ID", help="print the reply to a report id")
    mode.add_argument("--summary", action="store_true", help="print local store counts")
    ap.add_argument("--store", help=f"store path (env VOICE_TEST_REPORT_STORE; default <tools_dir>/{STORE_NAME})")
    ap.add_argument("--server-cmd", help="MCP server command (env VOICE_TEST_REPORT_SERVER_CMD; "
                                         f"default {DEFAULT_SERVER!r})")
    ap.add_argument("--timeout", type=float, default=20.0, help="seconds per server call (default 20)")
    a = ap.parse_args(argv)
    store_arg = a.store or os.environ.get("VOICE_TEST_REPORT_STORE")
    try:
        store_path = Path(os.path.expanduser(store_arg) if store_arg else os.path.join(tools_dir(), STORE_NAME))
    except InstallPathsError as e:
        print(f"voice_test_report: cannot resolve the store path: {e}", file=sys.stderr)
        return 2
    server_cmd = shlex.split(a.server_cmd or os.environ.get("VOICE_TEST_REPORT_SERVER_CMD")
                             or DEFAULT_SERVER)
    timeout = min(max(a.timeout, 1.0), 120.0)
    try:
        if not server_cmd:
            raise Refused("empty server command")
        if a.result:
            result(a.result, server_cmd, timeout)
        elif a.summary:
            with Store(store_path) as st:
                summary(st)
        elif a.digest:
            with Store(store_path) as st:
                if flush_digest(st, server_cmd, timeout, time.time(), force=True) is None:
                    print("digest: nothing held")
        else:
            src = a.record or "-"
            raw = sys.stdin.read(MAX_INPUT + 1) if src == "-" else Path(src).read_text(encoding="utf-8")
            rec = parse_record(raw)
            with Store(store_path) as st:
                report(rec, st, server_cmd, timeout)
    except Refused as e:
        print(f"voice_test_report: refused: {e}", file=sys.stderr)
        return 2
    except SendFailed as e:
        print(f"voice_test_report: send failed, nothing recorded: {e}", file=sys.stderr)
        return 1
    except StoreUnreadable as e:  # #14013: a store fault is not a send failure
        print(f"voice_test_report: store unreadable, nothing sent or recorded: {e}", file=sys.stderr)
        return 1
    except OSError as e:
        print(f"voice_test_report: {e}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
