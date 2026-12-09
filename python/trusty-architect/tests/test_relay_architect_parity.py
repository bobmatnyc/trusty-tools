"""Tests for the relay.sh behaviour the Architect's own copy has and the shipped
copy lacked (#13061, the Architect's 2026-12-09 ruling): --queue-ok, --kind,
--urgent, the inbox/relays.jsonl line and the task_steer entry for an ar-Txx id.

Same stubs as test_relay_send: a stub tmux, sleep and date first on PATH. The
inbox is the stub's own dir (test_relay.Stub.run); the dashboard store is
conftest's tmp DASHBOARD_ROOT."""
import json
import os
import subprocess
import sys

import pytest

from test_relay import TEXT, box
from test_relay_send import BUSY, SendStub, sent

DB = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts", "dashboard-db.py")


def test_queue_ok_types_at_once_into_a_busy_box(tmp_path):
    stub = SendStub(tmp_path, [BUSY, box(TEXT)])
    out = stub.send("--queue-ok", "tm-api", TEXT)
    assert out.returncode == 0 and out.stdout.startswith("tm-api sent "), out
    assert stub.poll_sleeps() == []          # no 15 s poll: the text queues behind the turn
    assert stub.sends() == sent(TEXT)


@pytest.mark.parametrize("kind,text,code,sends", [
    ("raw", "plain words, no marker", 0, sent("plain words, no marker")),  # no marker, no task check
    ("status", TEXT, 1, []),                 # every kind but raw is task-checked
])
def test_kind_raw_sends_unmarked_text_and_other_kinds_are_task_checked(tmp_path, kind, text, code, sends):
    stub = SendStub(tmp_path, [box(), box(text)])
    stub.task_ref_mode("refuse")
    out = stub.send("--kind", kind, "tm-api", text)
    assert out.returncode == code, out
    if code:
        assert "tm-api NO-TASK" in out.stdout, out
    assert stub.sends() == sends


def test_urgent_is_accepted_and_exempts_the_task_check(tmp_path):
    stub = SendStub(tmp_path, [box(), box(TEXT)])
    stub.task_ref_mode("refuse")             # TEXT carries no Task: id
    out = stub.send("--urgent", "tm-api", TEXT)
    assert out.returncode == 0 and out.stdout.startswith("tm-api sent "), out
    assert stub.sends() == sent(TEXT)


def test_a_sent_relay_appends_one_line_to_relays_jsonl(tmp_path):
    text = f"{TEXT} Task: zz-T0x"
    stub = SendStub(tmp_path, [box(), box(text)])
    out = stub.send("tm-api", text)
    assert out.returncode == 0, out
    lines = (stub.dir / "inbox" / "relays.jsonl").read_text().splitlines()
    assert len(lines) == 1, lines
    rec = json.loads(lines[0])
    assert sorted(rec) == ["kind", "session", "task", "text", "ts"], rec
    assert (rec["session"], rec["kind"], rec["text"], rec["task"]) == ("tm-api", "relay", text, "zz-T0x")


def test_a_relay_naming_an_ar_task_logs_a_steering_entry(tmp_path):
    root = os.environ["DASHBOARD_ROOT"]   # conftest: a tmp store, never the live one
    doc = {"kind": "task", "status": "open", "il": "ar-T9c", "title": "t", "progress": {"pct": 0}}
    r = subprocess.run([sys.executable, DB, "--root", root, "set", "items", "T01", "--json", json.dumps(doc)],
                       capture_output=True, text=True)
    assert r.returncode == 0, r.stderr
    text = f"{TEXT} ar-T9c"
    stub = SendStub(tmp_path, [box(), box(text)])
    out = stub.send("tm-api", text)
    assert out.returncode == 0, out
    got = json.loads(subprocess.run([sys.executable, DB, "--root", root, "get", "items", "T01"],
                                    capture_output=True, text=True).stdout)
    steer = (got.get("data") or got)["steer_requests"]
    assert [(e["text"], e["by"]) for e in steer] == [(f"relayed to tm-api: {text}", "tm-architect")], steer
