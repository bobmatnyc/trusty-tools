"""Tests for scripts/task_steer.py (#13061): relay.sh adds a Steering log entry to
the open task a ledger task id names; a hook failure never reaches the caller."""
import json
import os
import subprocess
import sys
from unittest import mock

SCRIPTS = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts")
sys.path.insert(0, SCRIPTS)
import task_steer as ts  # noqa: E402

DB = os.path.join(SCRIPTS, "dashboard-db.py")
TASK = {"id": "T01", "version": 3, "data": {"kind": "task", "status": "open", "il": "zz-T9c", "title": "t",
                                            "steer_requests": []}}
DOC = {"kind": "task", "status": "open", "il": "zz-T9c", "title": "t", "progress": {"pct": 0}}


def test_steering_text_keeps_up_to_1300_characters():
    p = ts.plan_append([TASK], "zz-T9c", "x" * 1400, "tm-architect")
    assert len(p[2]["steer_requests"][0]["text"]) == 1300


def test_append_targets_the_open_task_by_il_and_skips_a_repeat_of_the_newest():
    p = ts.plan_append([TASK], "zz-T9c", "next: ship", "tm-architect")
    entry = p[2]["steer_requests"][0]
    assert (p[0], p[1], entry["text"], entry["by"]) == ("T01", 3, "next: ship", "tm-architect")
    twice = {"id": "T01", "version": 4, "data": dict(TASK["data"], steer_requests=p[2]["steer_requests"])}
    assert ts.plan_append([twice], "zz-T9c", "next: ship", "tm-architect") is None
    assert ts.plan_append([TASK], "zz-Tzz", "x", "me") is None   # no such task


def test_append_swallows_a_dashboard_failure():
    with mock.patch.object(ts, "list_items", side_effect=RuntimeError("down")):
        assert ts.append("zz-T9c", "x") is False


def test_a_failed_update_prints_one_clear_line(capsys):
    class R:
        returncode, stdout, stderr = 1, "", "boom"
    with mock.patch.object(ts, "_db", return_value=R()):
        assert ts.append("zz-T9c", "x", items=[TASK]) is False
    assert capsys.readouterr().err.strip() == "task_steer: steering line not written for zz-T9c: boom"


def test_cli_add_writes_the_entry_end_to_end(tmp_path):
    root = str(tmp_path)
    r = subprocess.run([sys.executable, DB, "--root", root, "set", "items", "T01", "--json", json.dumps(DOC)],
                       capture_output=True, text=True)
    assert r.returncode == 0, r.stderr
    env = dict(os.environ, DASHBOARD_ROOT=root)
    out = subprocess.run([sys.executable, os.path.join(SCRIPTS, "task_steer.py"), "add", "zz-T9c", "relayed to tm-x: go"],
                         capture_output=True, text=True, env=env, cwd=root)
    assert out.stdout.strip() == "ok", out.stderr
    got = json.loads(subprocess.run([sys.executable, DB, "--root", root, "get", "items", "T01"],
                                    capture_output=True, text=True).stdout)
    assert [x["text"] for x in (got.get("data") or got)["steer_requests"]] == ["relayed to tm-x: go"]
