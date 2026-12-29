"""#13273: every poll cycle writes inbox/dashboard-live.json and inbox/dashboard-feed.json from one pane classification.

Covers: one cycle writes both files in the poller's inbox, the feed's live_state and idle_min equal the live file's rows,
and the dashboard's reader lists their sessions; a write failure of either file is an ERROR line in poll.log, and the
other file is still written; a feed-build failure is logged and the live file is still written; --dry-run writes
neither; dashboard_live_row's waiting branch. The token watcher's inputs point at empty tmp paths (conftest.py).
Test: tests/test_fleet_poll_dashboard.py
"""
import importlib.util
import json
import os

import dashboard_feed
import dashboard_harness
import pytest

SCRIPTS = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts")
_spec = importlib.util.spec_from_file_location("fleet_poll_dashboard_t", os.path.join(SCRIPTS, "fleet-poll.py"))
fp = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(fp)

R = "─" * 40
# The captures test_fleet_poll_idle.py pins: WITHOUT idles, NEWEST_WAITING is busy.
IDLE = f"⏺ Done.\n\n{R}\n❯ \n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n"
BUSY = f"✻ Brewed for 42s · done 1:13 AM\n\n✻ Waiting for 1 background agent to finish\n\n{R}\n❯ \n{R}\n  ⏵⏵ bypass\n"
NOW = 3_600.0   # the idle pane has been idle since 0.0: 60 whole minutes


def _pane(session, pane_id, cmd="2.1.283"):
    return {"session": session, "pane": pane_id, "cmd": cmd, "active": "11"}


@pytest.fixture
def fleet(monkeypatch, tmp_path):
    """A fake fleet of three panes (idle, busy, a shell) and the poller's inbox under tmp_path; returns the inbox."""
    panes = [(_pane("tm-idleproj", "%1"), IDLE), (_pane("tm-busyproj", "%2"), BUSY),
             (_pane("tm-shellproj", "%3", cmd="zsh"), "")]
    captures = {p["pane"]: cap for p, cap in panes}
    monkeypatch.setattr(fp, "list_panes", lambda: [p for p, _ in panes])
    monkeypatch.setattr(fp, "capture", lambda pid: captures[pid])
    monkeypatch.setattr(fp, "host_alerts", lambda now: [])
    monkeypatch.setattr(fp, "self_ctx_alerts", lambda now, dry_run: [])
    monkeypatch.setattr(fp, "watchdog_alerts", lambda *a: ([], ""))
    monkeypatch.setattr(fp, "dispatch_wake", lambda *a: "none")
    monkeypatch.setattr(fp, "self_refresh_step", lambda *a: "")
    inbox = tmp_path / "inbox"
    inbox.mkdir()
    monkeypatch.setenv("ARCHITECT_INBOX_DIR", str(inbox))   # pm_intake.inbox(), where the cycle writes both files
    (inbox / "events.jsonl").write_text("")
    for name, leaf in (("EVENTS", "events.jsonl"), ("ALERTS", "alerts.jsonl"), ("LOG", "poll.log")):
        monkeypatch.setattr(fp, name, str(inbox / leaf))
    monkeypatch.setattr(fp, "QUIET_SESSIONS_FILE", str(tmp_path / "quiet-sessions.txt"))
    return inbox


def _cycle(dry_run=False):
    fp.cycle({"panes": {"tm-idleproj|%1": {"idle_since": 0.0}}}, dry_run=dry_run, now=NOW)


def _read(path):
    with open(path) as f:
        return json.load(f)


def _log(inbox):
    path = inbox / "poll.log"
    return path.read_text() if path.exists() else ""


EXPECTED_LIVE = {"tm-idleproj": {"state": "idle", "idle_min": 60}, "tm-busyproj": {"state": "working", "idle_min": 0},
                 "tm-shellproj": {"state": "exited", "idle_min": 0}}


def test_a_cycle_writes_both_dashboard_files(fleet):
    _cycle()
    live = _read(fleet / "dashboard-live.json")
    feed = _read(fleet / "dashboard-feed.json")
    assert live == EXPECTED_LIVE
    # One content basis: the feed is built from this cycle's live map.
    assert set(feed["sessions"]) == set(live)
    for name, row in live.items():
        assert (feed["sessions"][name]["live_state"], feed["sessions"][name]["idle_min"]) == (row["state"], row["idle_min"])
    assert feed["fleet"]["agents_main"] == 2   # the exited pane runs no main agent
    assert "dashboard ERROR" not in _log(fleet)
    assert not [p for p in os.listdir(fleet) if p.endswith(".tmp")]   # each written by temp file plus rename
    # Readers stay compatible: the dashboard lists the sessions the two files name.
    assert dashboard_harness.shown_names(live, feed) == sorted(live)


@pytest.mark.parametrize("blocked,written", [("dashboard-feed.json", "dashboard-live.json"),
                                             ("dashboard-live.json", "dashboard-feed.json")])
def test_a_dashboard_write_failure_is_logged_not_swallowed(fleet, blocked, written):
    (fleet / blocked).mkdir()   # os.replace of a file onto a directory fails
    _cycle()
    errors = [line for line in _log(fleet).splitlines() if "dashboard ERROR" in line]
    assert len(errors) == 1 and f"dashboard ERROR {blocked}: write" in errors[0], _log(fleet)
    assert "panes=3" in _log(fleet)   # the cycle still ran to its summary line
    assert (fleet / written).is_file()   # one file's failure never skips the other


def test_a_feed_build_failure_is_logged_and_the_live_file_still_written(fleet, monkeypatch):
    monkeypatch.setattr(dashboard_feed, "tw", None)   # the usage watcher module is missing
    _cycle()
    assert "dashboard ERROR dashboard-feed.json: build TokenWatchMissing" in _log(fleet)
    assert _read(fleet / "dashboard-live.json") == EXPECTED_LIVE
    assert not (fleet / "dashboard-feed.json").exists()


def test_a_dry_run_cycle_writes_neither_dashboard_file(fleet):
    _cycle(dry_run=True)
    assert not (fleet / "dashboard-live.json").exists() and not (fleet / "dashboard-feed.json").exists()


@pytest.mark.parametrize("info", [{"dialog": ("norm", "detail"), "busy": False}, {"question": "A or B?", "busy": False}])
def test_a_dialog_or_question_pane_is_waiting(info):
    assert fp.dashboard_live_row(info, {"idle_since": 0.0}, NOW) == {"state": "waiting", "idle_min": 0}
