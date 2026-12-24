"""#14005: il_check.py, the poller's daily check that every live session has a readable Intent Ledger.

Every test builds its own Architect directory and gives the clock and the tmux answer; none reaches a real tmux server,
home folder or ledger.
"""
import importlib.util
import json
import os
import subprocess

import pytest

import dashboard_harness_base as base
import dashboard_il as dil
import il_check as ic

SCRIPTS = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts")
NOON = 1792584000          # 12:00 of a UTC day
DAY = 86400
LEDGER = {"schema": 1, "code": "al", "v": 0, "config": {}, "goals": [], "items": [], "tasks": [], "next": {}}


def _load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(SCRIPTS, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


@pytest.fixture(autouse=True)
def _on_with_one_fake_server(monkeypatch, tmp_path):
    monkeypatch.delenv("IL_CHECK", raising=False)
    monkeypatch.setenv("TMUX_SOCKET", str(tmp_path / "no.sock"))   # pins one server: no socket directory is listed


@pytest.fixture
def root(tmp_path):
    """An Architect directory with one known project, alpha, whose sessions tm-alpha and tm-beta have ledgers."""
    d = tmp_path / "architect"
    alpha = tmp_path / "alpha"
    (d / "local" / "projects").mkdir(parents=True)
    (d / "local" / "projects" / "roots.json").write_text(json.dumps({"alpha": str(alpha)}))
    put(alpha, "tm-alpha", "dbatg")
    put(alpha, "tm-beta", "datg")
    return str(d)


def put(project, session, store, text=None):
    p = os.path.join(str(project), ".trusty-mpm", store, session)
    os.makedirs(p, exist_ok=True)
    with open(os.path.join(p, "state.json"), "w") as f:
        f.write(json.dumps(LEDGER) if text is None else text)


def tmux(*names, rc=0, err=""):
    return lambda argv, **kw: subprocess.CompletedProcess(argv, rc, "".join(n + "\n" for n in names), err)


def go(root, now=NOON, run=None, **kw):
    run = run or tmux("tm-alpha", "tm-beta")
    return ic.step(root, now=now, checks=lambda r, t: ic.run_checks(r, t, run), **kw)


def path(root):
    return os.path.join(root, "local", "il-check.json")


def shown(root, now=NOON):
    """`daily_check` as GET /api/il returns it."""
    return dil.aggregate({}, os.path.join(root, "local", "il-schedule.json"), os.path.join(root, "local", "il"), now)["daily_check"]


def test_every_live_session_with_a_ledger_is_ok(root):
    assert shown(root)["status"] == "never"
    go(root)
    got = shown(root, NOON + 60)
    assert (got["status"], got["at"], got["age_s"], got["sessions"], got["findings"]) == (
        "ok", ic._utc(NOON).strftime(ic.TIME), 60, 2, [])
    assert os.listdir(os.path.join(root, "local")).count("il-check.json") == 1
    assert not [n for n in os.listdir(os.path.join(root, "local")) if ".tmp" in n]


def test_a_live_session_without_a_readable_ledger_fails(root, tmp_path):
    put(tmp_path / "alpha", "tm-beta", "datg", json.dumps(LEDGER)[:30])
    put(tmp_path / "alpha", "tm-not-running", "dbatg", "{cut")            # not live: no finding
    go(root, run=tmux("tm-alpha", "tm-beta", "tm-lost", "tm-architect-poll", "other"))
    got = shown(root)
    assert got["status"] == "failed"
    assert [(f["check"], f["session"]) for f in got["findings"]] == [("ledgers", "tm-beta"), ("ledgers", "tm-lost")]
    assert "unreadable" in got["findings"][0]["problem"] and "no ledger" in got["findings"][1]["problem"]


def test_a_tmux_server_that_cannot_be_read_is_unknown(root, monkeypatch):
    def absent(argv, **kw):
        raise FileNotFoundError("tmux")
    for i, run in enumerate((absent, tmux(rc=1, err="permission denied"))):
        go(root, NOON + i * DAY, run)
        got = shown(root, NOON + i * DAY)
        assert (got["status"], bool(got["error"])) == ("unknown", True)
    # one of two servers: what the readable one shows is still checked, and the result stays unknown
    monkeypatch.delenv("TMUX_SOCKET")
    monkeypatch.setattr(base.fleet_poll_io, "socket_dir", lambda: "/nonexistent")
    monkeypatch.setattr(base.fleet_poll_io, "workspace_servers", lambda d, unread: ["tm-ws-a"])
    def one_down(argv, **kw):
        return tmux(rc=1, err="permission denied")(argv) if "-L" in argv else tmux("tm-alpha", "tm-lost")(argv)
    go(root, NOON + 2 * DAY, one_down)
    got = shown(root, NOON + 2 * DAY)
    assert (got["status"], [f["session"] for f in got["findings"]]) == ("unknown", ["tm-lost"])


def test_a_result_older_than_a_day_and_the_margin_is_missed(root):
    go(root)
    assert shown(root, NOON + DAY + ic.MARGIN_S)["status"] == "ok"
    late = shown(root, NOON + DAY + ic.MARGIN_S + 1)
    assert (late["status"], late["result"], late["age_s"]) == ("missed", "ok", DAY + ic.MARGIN_S + 1)


def test_a_restarted_poller_neither_repeats_nor_skips_a_day(root):
    def poller(now):
        """One cycle of a poller process started just now: nothing is kept in memory."""
        fresh, ran = _load("il_check_restarted", "il_check.py"), []
        fresh.step(root, now=now, checks=lambda r, t: ran.append(t) or fresh._doc(t, "ok", "", 0, []))
        return len(ran)
    midnight = NOON + DAY // 2
    assert [poller(t) for t in (NOON, NOON + 60, midnight - 1)] == [1, 0, 0]
    assert [poller(t) for t in (midnight, midnight + 60, midnight + DAY - 1)] == [1, 0, 0]
    assert [poller(t) for t in (midnight + 3 * DAY, midnight + 3 * DAY + 60)] == [1, 0]    # after days switched off


def test_a_check_that_raises_is_recorded_as_failed(root):
    def broken(r, t):
        raise RuntimeError("boom")
    lines = []
    assert ic.step(root, now=NOON, log=lines.append, checks=broken)["result"] == "failed"
    got = shown(root)
    assert got["status"] == "failed" and "RuntimeError: boom" in got["error"]
    assert "il-check failed" in lines[0]
    assert ic.step(root, now=NOON + 60, checks=broken) is None               # recorded: not run again that day


def test_a_result_that_cannot_be_saved_keeps_the_old_one_and_is_tried_again(root, monkeypatch):
    go(root)
    def full(*a):
        raise OSError("no space left")
    lines = []
    with monkeypatch.context() as m:
        m.setattr(ic.os, "replace", full)
        assert go(root, NOON + DAY, log=lines.append) is None
        go(root, NOON + DAY, log=full)                                       # a log that fails too stops nothing
    assert "no result saved" in lines[0]
    assert shown(root, NOON + DAY)["at"] == ic._utc(NOON).strftime(ic.TIME)
    assert not [n for n in os.listdir(os.path.join(root, "local")) if ".tmp" in n]
    assert go(root, NOON + DAY + 60)["result"] == "ok"


GOOD = {"schema": 1, "at": "2026-10-21T12:00:00Z", "result": "ok", "error": "", "sessions": 0, "findings": [], "findings_total": 0}


@pytest.mark.parametrize("text", [
    "", json.dumps(GOOD)[:40], "[]", "\x00", " " * (ic.MAX_RESULT + 1),
    json.dumps(dict(GOOD, result="fine")), json.dumps(dict(GOOD, at="yesterday")), json.dumps(dict(GOOD, at=None)),
    json.dumps(dict(GOOD, at="2126-10-21T12:00:00Z")), json.dumps(dict(GOOD, schema=2)), json.dumps(dict(GOOD, findings=None)),
    json.dumps(dict(GOOD, findings=[{"session": "tm-x", "problem": "p"}])),
])
def test_a_corrupt_result_reads_as_failed_and_is_run_again(root, text):
    with open(path(root), "w") as f:
        f.write(text)
    got = shown(root)
    assert (got["status"], got["result"], bool(got["error"])) == ("failed", None, True)
    assert go(root)["result"] == "ok"
    assert shown(root)["status"] == "ok"


@pytest.fixture
def fp(root, tmp_path, monkeypatch):
    """fleet-poll.py on `root`, with its cycle replaced: no pane, alert or key is touched."""
    mod = _load("fleet_poll_il_check", "fleet-poll.py")
    for name, value in (("ROOT", root), ("INBOX", str(tmp_path)), ("LOG", str(tmp_path / "poll.log")),
                        ("STATE", str(tmp_path / "poll-state.json")), ("LOCK", str(tmp_path / "poll.lock"))):
        monkeypatch.setattr(mod, name, value)
    monkeypatch.setattr(mod, "cycle", lambda state, dry_run: None)
    yield mod
    while mod._HELD_LOCK:
        os.close(mod._HELD_LOCK.pop())


def test_the_poller_runs_the_check_even_when_its_cycle_fails(fp, root, monkeypatch, tmp_path):
    def bad_cycle(state, dry_run):
        raise fp.TmuxError("list-panes")
    monkeypatch.setattr(fp, "cycle", bad_cycle)
    monkeypatch.setattr(fp.il_check, "live_sessions", lambda now, run=None: (["tm-alpha"], True))
    assert fp.main(["--once", "--interval", "60"]) == 0
    with open(path(root)) as f:
        assert json.load(f)["result"] == "ok"
    assert "il-check ok" in (tmp_path / "poll.log").read_text()


def test_a_failing_check_does_not_stop_the_poller(fp, root, monkeypatch):
    def broken(now, run=None):
        raise RuntimeError("boom")
    monkeypatch.setattr(fp.il_check, "live_sessions", broken)
    assert fp.main(["--once", "--interval", "60"]) == 0
    with open(path(root)) as f:
        assert json.load(f)["result"] == "failed"


def test_a_dry_run_checks_and_writes_nothing(fp, root, monkeypatch):
    monkeypatch.setattr(fp.il_check, "live_sessions", lambda now, run=None: pytest.fail("a dry run ran the check"))
    assert fp.main(["--dry-run", "--interval", "60"]) == 0
    assert not os.path.exists(path(root))
