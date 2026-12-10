"""Tests for the relay.sh behaviour the Architect's own copy has and the shipped
copy lacked (#13061, the Architect's 2026-12-09 ruling): --queue-ok, --kind,
--urgent, the inbox/relays.jsonl line and the task_steer entry for a ledger task id.

Same stubs as test_relay_send: a stub tmux, sleep and date first on PATH. The
inbox is the stub's own dir (test_relay.Stub.run); the dashboard store is
conftest's tmp DASHBOARD_ROOT."""
import json
import os
import subprocess
import sys

import pytest

from test_relay import MARK, TEXT, box
from test_relay_send import BUSY, STAMP, SUPERVISOR, SendStub, sent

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
    doc = {"kind": "task", "status": "open", "il": "zz-T9c", "title": "t", "progress": {"pct": 0}}
    r = subprocess.run([sys.executable, DB, "--root", root, "set", "items", "T01", "--json", json.dumps(doc)],
                       capture_output=True, text=True)
    assert r.returncode == 0, r.stderr
    text = f"{TEXT} zz-T9c"
    stub = SendStub(tmp_path, [box(), box(text)])
    out = stub.send("tm-api", text)
    assert out.returncode == 0, out
    got = json.loads(subprocess.run([sys.executable, DB, "--root", root, "get", "items", "T01"],
                                    capture_output=True, text=True).stdout)
    steer = (got.get("data") or got)["steer_requests"]
    assert [(e["text"], e["by"]) for e in steer] == [(f"relayed to tm-api: {text}", "tm-architect")], steer


# --- the Architect's 2026-12-09 23:19Z rulings (C1-C4) -------------------------------

@pytest.mark.parametrize("flags,ok", [([], False), (["--kind", "status"], False), (["--kind", "raw"], True)])
def test_c1_a_supervisor_marker_is_refused_unless_kind_raw(tmp_path, flags, ok):
    stub = SendStub(tmp_path, [box(), box(SUPERVISOR)])
    out = stub.send(*flags, "tm-api", SUPERVISOR)
    if ok:
        assert out.returncode == 0 and stub.sends() == sent(SUPERVISOR), out
    else:
        assert out.returncode == 1 and "NO-MARKER" in out.stdout and stub.calls() == [], out


def test_c2_check_keeps_the_merged_output_and_exit_code(tmp_path):
    stub = SendStub(tmp_path, [box()])
    out = stub.send("--check", "tm-api", TEXT)
    assert (out.returncode, out.stdout) == (0, f"tm-api CHECK box=empty would send: {TEXT}\n"), out
    assert stub.sends() == [] and not (stub.dir / "inbox" / "relays.jsonl").exists()


def test_c4_raw_still_needs_a_typed_box_after_typing(tmp_path):
    stub = SendStub(tmp_path, [box(), box()])   # the typed text never reached the box
    out = stub.send("--kind", "raw", "tm-api", "plain words")
    assert out.returncode == 1 and "tm-api NOT-OURS input=empty" in out.stdout, out
    assert stub.sends() == ["send-keys -t =tm-api: -l plain words"]   # typed, no Enter


VOICE = "[Ada via Codex voice 20:16Z] ship the release"


@pytest.mark.parametrize("flags,body,typed,ok", [
    ([], f"{MARK} {VOICE}", f"{MARK} {VOICE}", True),           # marked text, then the owner's voice tag
    (["--stamp"], VOICE, f"{STAMP} {VOICE}", True),              # stamped: the tag follows the stamp
    ([], f"{MARK} [Eve via Codex voice 20:16Z] ship", None, False),   # not the configured owner
    ([], f"{MARK} ship it [Ada via Codex voice 20:16Z]", None, False),  # the tag must lead the body
])
def test_c3_the_owners_voice_text_is_exempt_from_the_task_check(tmp_path, flags, body, typed, ok):
    stub = SendStub(tmp_path, [box(), box(typed or body)])
    stub.task_ref_mode("refuse")             # no Task: id anywhere
    out = stub.send(*flags, "tm-api", body)
    if ok:
        assert out.returncode == 0 and stub.sends() == sent(typed), out
    else:
        assert out.returncode == 1 and "tm-api NO-TASK" in out.stdout and stub.sends() == [], out


@pytest.mark.parametrize("flags,ok", [([], False), (["--urgent"], True)])
def test_c3_urgent_text_is_checked_and_only_the_flag_is_exempt(tmp_path, flags, ok):
    text = f"{MARK} URGENT: stop the merge"
    stub = SendStub(tmp_path, [box(), box(text)])
    stub.task_ref_mode("refuse")
    out = stub.send(*flags, "tm-api", text)
    if ok:
        assert out.returncode == 0 and stub.sends() == sent(text), out
    else:
        assert out.returncode == 1 and "tm-api NO-TASK" in out.stdout and stub.sends() == [], out


# --- the steering hook's budget (the Architect's GO, 2026-12-10 00:00Z) ----------------

# Logs each dashboard-db.py `list` and `update` call the relay's python children make.
TRACE_SITE = """import sys, os
a = getattr(sys, "argv", None) or []
if a and a[0].endswith("dashboard-db.py"):
    verb = next((v for v in a[1:] if v in ("list", "update")), None)
    if verb:
        with open(os.environ["STEER_TRACE"], "a") as f:
            f.write(verb + "\\n")
"""


def test_a_relay_lists_items_once_and_steers_at_most_five_refs(tmp_path):
    root = os.environ["DASHBOARD_ROOT"]
    refs = [f"zz-Ta{i}" for i in range(1, 8)]          # 7 distinct ledger ids, each an open task
    for i, ref in enumerate(refs, 1):
        doc = {"kind": "task", "status": "open", "il": ref, "title": "t", "progress": {"pct": 0}}
        r = subprocess.run([sys.executable, DB, "--root", root, "set", "items", f"T0{i}", "--json", json.dumps(doc)],
                           capture_output=True, text=True)
        assert r.returncode == 0, r.stderr
    site = tmp_path / "site"
    site.mkdir()
    (site / "sitecustomize.py").write_text(TRACE_SITE)
    trace = tmp_path / "trace.log"
    text = f"{TEXT} " + " ".join(refs)
    stub = SendStub(tmp_path, [box(), box(text)])
    out = stub.send("tm-api", text, env_extra={"PYTHONPATH": str(site), "STEER_TRACE": str(trace)})
    assert out.returncode == 0 and out.stdout.startswith("tm-api sent "), out
    calls = trace.read_text().splitlines() if trace.exists() else []
    assert calls.count("list") == 1 and calls.count("update") == 5, calls
    steered = []
    for i in range(1, 8):
        got = json.loads(subprocess.run([sys.executable, DB, "--root", root, "get", "items", f"T0{i}"],
                                        capture_output=True, text=True).stdout)
        if (got.get("data") or got).get("steer_requests"):
            steered.append(refs[i - 1])
    assert steered == refs[:5]                          # the first five, in order of appearance
