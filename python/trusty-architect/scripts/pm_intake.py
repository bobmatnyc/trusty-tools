#!/usr/bin/env python3
"""PM-message intake: PMs queue messages, the poller wakes the Architect only on some.

Why: every SendMessage from a PM starts a full Architect turn, including acks and
progress notes (the owner D10 2026-10-12: the filter and wake digest are an Architect
feature). A PM that appends to inbox/pm-messages.jsonl instead lets the poller decide.
What: `notify` appends one JSON line (used by pm-notify.sh) and reads it back. It never prints a bare
`queued` (#10723): exit 0 prints `queued-local <id>: ... delivery unconfirmed` (appended and read back,
not yet acked by the Architect); exit 2 means nothing was appended (bad arguments or a failed write).
`receipt <id>` exits 0 with `acked <id>: <outcome>` once inbox/pm-acks.jsonl holds an ack for the id,
3 while it does not, 2 for an unknown id (datg's scheme: 2 error, 3 saved but unconfirmed).
`classify` is a pure rule
function returning (wake|hold, reason): kinds decision, blocker, head, done always wake;
`urgent` wakes any kind; an unknown or missing kind wakes; a head without a 7+ hex SHA
wakes as unknown; ack/progress/fyi are held, unless the text asks for a ruling
(`?` or approve|choose|which), which raises it to a wake. `read_new` reads by byte
offset and drops a repeat of (session, kind, pr, head, text) within 30 min.
fleet-poll.py calls `skip_backlog` then `poll_step` each cycle (#10764); an MCP message's wake text
carries the `origin` prefix. `step` holds a wake for an MCP message already acked or replied (#11826).
Cursor commands (D39): `unread [--wake-only]`, `ack <id>... --outcome T [--no-reply-needed]`, `ack-through <id> --outcome T [--no-reply-needed]`,
`push-due [--mark]` (logic in pm_cursor.py; acks go to inbox/pm-acks.jsonl).
Test: scripts/test_pm_intake.py, scripts/test_pm_cursor.py, tests/test_pm_intake_receipt.py
"""
import argparse
import hashlib
import json
import os
import re
import sys
import time
from datetime import datetime, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
if HERE not in sys.path:     # python3 -I drops the script directory
    sys.path.insert(0, HERE)
import task_tag  # noqa: E402  (#11101: a pure Task: tag line never asks)

WAKE_MSG_KINDS = {"decision", "blocker", "head", "done"}
HOLD_MSG_KINDS = {"ack", "progress", "fyi"}
ASKS = re.compile(r"\?|\b(approve|choose|which)\b", re.I)
SNAPSHOT = re.compile(r"\.trusty-mpm/sessions/\S*session-\d{8}-\d{6}\.md")
SHA = re.compile(r"^[0-9a-f]{7,40}$", re.I)
DEDUP_SECONDS = 30 * 60


def inbox():
    return os.environ.get("ARCHITECT_INBOX_DIR") or os.environ.get("SUPERVISOR_INBOX_DIR") or os.path.join(ROOT, "inbox")


def messages_path():
    return os.path.join(inbox(), "pm-messages.jsonl")


def iso(ts=None):
    return datetime.fromtimestamp(time.time() if ts is None else ts, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def msg_id(line):
    return hashlib.sha1(line.encode()).hexdigest()[:12]


def classify(msg):
    """(wake|hold, reason) for one message dict. Pure."""
    kind = str(msg.get("kind") or "")
    if msg.get("urgent"):
        return "wake", f"urgent {kind or 'unknown'}"
    if kind == "head":
        if SHA.match(str(msg.get("head") or "")):
            return "wake", "head ready for clearance"
        return "wake", "head without a valid SHA (unknown)"
    if kind in WAKE_MSG_KINDS:
        return "wake", kind
    if kind in HOLD_MSG_KINDS:
        if ASKS.search(task_tag.strip_tags(str(msg.get("text") or ""))):   # #11101: a Task: tag line never asks
            return "wake", f"{kind} text asks for a ruling"
        if SNAPSHOT.search(str(msg.get("text") or "")):
            return "wake", "snapshot ready for refresh"
        return "hold", kind
    return "wake", f"unknown kind {kind!r}"


def read_new(state, path=None):
    """[(msg, line)] added since state['pm_offset'], repeats within 30 min marked dup.

    A first run reads from byte 0: the file is new, so nothing is backlog. A smaller
    file than the offset was rotated and is read from 0.
    """
    path = path or messages_path()
    size = os.path.getsize(path) if os.path.exists(path) else 0
    off = state.get("pm_offset", 0)
    if size < off:
        off = 0
    out = []
    if size > off:
        with open(path, "rb") as f:
            f.seek(off)
            chunk = f.read()
        end = chunk.rfind(b"\n") + 1  # leave a partial last line for the next cycle
        off += end
        seen = state.setdefault("pm_seen", {})
        now = time.time()
        for line in chunk[:end].decode("utf-8", "replace").splitlines():
            try:
                msg = json.loads(line)
            except ValueError:
                continue
            if not isinstance(msg, dict):
                continue
            key = "|".join(str(msg.get(k) or "") for k in ("session", "kind", "pr", "head", "text"))
            if now - seen.get(key, 0) < DEDUP_SECONDS:
                msg["dup"] = True
            else:
                seen[key] = now
            out.append((msg, line))
        for k in [k for k, t in seen.items() if now - t >= DEDUP_SECONDS]:
            del seen[k]
    state["pm_offset"] = off
    return out


def _answered(msg, mid):
    """True for an MCP-channel message whose id already has an ack row or a reply row."""
    import pm_cursor   # lazy: pm_cursor imports this module
    return pm_cursor.is_mcp(msg) and (mid in pm_cursor.acked_ids() or mid in pm_cursor.replied_ids())


def step(state, alert_fn, now):
    """(wake alerts, triage records for every message). Reads the queue once."""
    alerts, recs = [], []
    for msg, line in read_new(state):
        decision, reason = classify(msg)
        if msg.get("dup"):
            decision, reason = "hold", "duplicate within 30 min"
        session = str(msg.get("session") or "")
        mid = msg_id(line)
        if decision == "wake" and _answered(msg, mid):   # #11826: an MCP message already acked or replied wakes no one
            decision, reason = "hold", "mcp message already acked or replied"
        recs.append({"ts": iso(now), "id": mid, "kind": "pm_message", "session": session,
                     "decision": "wake" if decision == "wake" else "log",
                     "path": "rule:pm_intake", "reason": reason})
        if decision == "wake":
            bits = [str(msg.get("kind") or "?")]
            if msg.get("pr"):
                bits.append(f"PR#{msg['pr']}")
            if msg.get("head"):
                bits.append(str(msg["head"])[:10])
            alerts.append(alert_fn("pm_message", mid, f"{origin(msg, mid)}{' '.join(bits)}: {msg.get('text') or ''}",
                                   session, "", now))
    return alerts, recs


def origin(msg, mid):
    """The wake-text prefix naming an outside MCP sender; empty for a PM's own message.

    Why: #10764: an architect_send message is not the owner's word (DOC-82 LDG-9.4.2), and the wake must say so.
    What: `[OUTSIDE MCP sender=<sender>, not the owner; id <mid>] ` when source is "mcp" (sender capped at 64
    characters, "?" when absent), else "".
    Test: test_outside_mcp_wake_text_names_the_sender
    """
    if msg.get("source") != "mcp":
        return ""
    sender = str(msg.get("sender") or "?")[:64]
    return f"[OUTSIDE MCP sender={sender}, not the owner; id {mid}] "


def skip_backlog(state, path=None):
    """Start an upgraded poller's cursor at the queue's last whole line.

    Why: #10764: a poll state from before the poller read the queue has no pm_offset, and the queue holds
    every message ever sent; reading from byte 0 would wake the Architect with all of them.
    `pm_intake.py unread` still lists the unacked ones.
    What: when `state` has poll history ("sessions") but no "pm_offset", sets pm_offset to the end of the
    queue's last complete line (0 when the file is absent). A fresh state is untouched: a fresh install reads
    from byte 0.
    Test: test_an_upgraded_poll_state_skips_the_backlog
    """
    if "pm_offset" in state or "sessions" not in state:
        return
    try:
        with open(path or messages_path(), "rb") as f:
            data = f.read()
    except OSError:
        data = b""
    state["pm_offset"] = data.rfind(b"\n") + 1


def poll_step(state, alert_fn, now, triage_path, dry_run=False):
    """Wake alerts (kind pm_message) for the poller; held messages go to triage.jsonl as log.

    Why: fleet-poll.py takes one call here and no other change. Wake alerts are logged
    by the poller's own triage step (pm_message is in alert_triage.WAKE_KINDS).
    Test: test_poll_step_wakes_and_logs_held
    """
    alerts, recs = step(state, alert_fn, now)
    held = [r for r in recs if r["decision"] == "log"]
    if dry_run:
        for r in held:
            print(f"  pm-message held ({r['session']}): {r['reason']}")
    elif held:
        try:
            with open(triage_path, "a") as f:
                for r in held:
                    f.write(json.dumps(r, ensure_ascii=False) + "\n")
        except OSError as e:  # the offset already advanced: the wake alerts must still return
            print(f"pm_intake: triage write failed {type(e).__name__}: {e}", file=sys.stderr)
    return alerts


def notify(argv):
    ap = argparse.ArgumentParser(prog="pm-notify.sh", description="Queue a message for the Architect.")
    ap.add_argument("--kind", required=True, help="decision|blocker|head|done|ack|progress|fyi")
    ap.add_argument("--session", required=True, help="the sending PM's tmux session")
    ap.add_argument("--pr", type=int)
    ap.add_argument("--head", help="head SHA (7+ hex); required for kind head")
    ap.add_argument("--urgent", nargs="?", const="yes", help="wake whatever the kind (e.g. --urgent prod)")
    ap.add_argument("text", nargs="+")
    a = ap.parse_args(argv)
    msg = {"ts": iso(), "session": a.session, "kind": a.kind, "pr": a.pr, "head": a.head,
           "urgent": a.urgent, "text": " ".join(a.text)}
    text = json.dumps({k: v for k, v in msg.items() if v is not None}, ensure_ascii=False)
    line = (text + "\n").encode()
    try:
        append_read_back(messages_path(), line)
    except OSError as e:  # #10723: exit 2, never a queue claim
        print(f"pm_intake: append failed {type(e).__name__}: {e}; not queued", file=sys.stderr)
        sys.exit(2)
    mid = msg_id(text)
    print(f"queued-local {mid}: appended to {messages_path()}, delivery unconfirmed (not yet acked by the "
          f"Architect; do not resend; check: trusty-architect-inbox receipt {mid})")  # #13477: the Rust verb


def append_read_back(path, line):
    """One O_APPEND write, then read the written bytes back. OSError when either step fails.

    Why: #10723, the old notify printed `queued` from the write call alone.
    What: a short write or a read-back mismatch raises OSError; a pass proves only the local record.
    """
    os.makedirs(os.path.dirname(path), exist_ok=True)
    fd = os.open(path, os.O_RDWR | os.O_APPEND | os.O_CREAT, 0o644)
    try:
        n = os.write(fd, line)  # one O_APPEND write: concurrent PMs do not interleave
        end = os.lseek(fd, 0, os.SEEK_CUR)
        if n != len(line) or os.pread(fd, len(line), end - len(line)) != line:
            raise OSError(f"read-back mismatch after {n} of {len(line)} bytes")
    finally:
        os.close(fd)


def receipt(mid):
    """(exit, line): 0 acked (outcome observed in pm-acks.jsonl), 3 appended but unacked, 2 unknown id."""
    import pm_cursor
    if mid not in dict(pm_cursor.JsonlSource().messages()):
        return 2, f"pm_intake: unknown message id: {mid}"
    outcome = None
    try:
        with open(pm_cursor.acks_path(), encoding="utf-8", errors="replace") as f:
            for raw in f:
                try:
                    row = json.loads(raw)
                except ValueError:
                    continue
                if isinstance(row, dict) and row.get("id") == mid:
                    outcome = str(row.get("outcome") or "")
    except OSError:
        pass
    if outcome is None:
        return 3, f"queued-local {mid}: delivery unconfirmed (not yet acked by the Architect)"
    return 0, f"acked {mid}: {outcome}"


def _ack_summary(ids):
    """One line: count, first and last id (never one line per id)."""
    return f"acked {len(ids)}" + (f" first={ids[0]} last={ids[-1]}" if ids else "")


def cursor_cli(cmd, argv):
    import pm_cursor
    ap = argparse.ArgumentParser(prog=f"pm_intake.py {cmd}")
    if cmd == "unread":
        ap.add_argument("--wake-only", action="store_true")
    elif cmd == "push-due":
        ap.add_argument("--mark", action="store_true")
    else:
        ap.add_argument("ids", nargs="+" if cmd == "ack" else 1)
        ap.add_argument("--outcome", required=True)
        # #10764: the escape pm_cursor's ReplyRequired names, for an MCP message that needs no reply.
        ap.add_argument("--no-reply-needed", action="store_true")
    a = ap.parse_args(argv)
    try:
        if cmd == "unread":
            for m in pm_cursor.unread(wake_only=a.wake_only):
                print(f"{pm_cursor._line(m)} [{m['cls']}]")
        elif cmd == "push-due":
            print("\n".join(pm_cursor.push_due(a.mark)))
        elif cmd == "ack":
            print(_ack_summary(pm_cursor.ack(a.ids, a.outcome, no_reply_needed=a.no_reply_needed)))
        else:
            print(_ack_summary(pm_cursor.ack_through(a.ids[0], a.outcome, no_reply_needed=a.no_reply_needed)))
    except ValueError as e:
        sys.exit(f"pm_intake: {e}")


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "notify":
        notify(sys.argv[2:])
    elif len(sys.argv) == 3 and sys.argv[1] == "receipt":
        rc, out = receipt(sys.argv[2])
        print(out, file=sys.stderr if rc == 2 else sys.stdout)
        sys.exit(rc)
    elif len(sys.argv) > 1 and sys.argv[1] in ("unread", "ack", "ack-through", "push-due"):
        cursor_cli(sys.argv[1], sys.argv[2:])
    else:
        sys.exit("usage: pm_intake.py notify --kind K --session S [--pr N --head SHA --urgent] text"
                 " | receipt <id> | unread [--wake-only] | ack <id>... --outcome T [--no-reply-needed] | ack-through <id> --outcome T [--no-reply-needed] | push-due [--mark]")
