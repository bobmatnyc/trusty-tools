"""#13273: every poll cycle writes inbox/dashboard-live.json and inbox/dashboard-feed.json from one pane classification.

Covers: one cycle writes both files in the poller's inbox, the feed's live_state and idle_min equal the live file's rows,
and the dashboard's reader lists their sessions; a write failure of either file is an ERROR line in poll.log, the other
file is still written, and the failed file is removed so the dashboard reads that source as missing, not fresh; a
failed replace leaves no .tmp; a feed-build failure is logged, the old feed removed and the live file still written;
--dry-run writes neither; a session's panes merge as waiting > working > idle > exited. The token watcher's inputs
point at empty tmp paths (conftest.py).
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


THREE = [(_pane("tm-idleproj", "%1"), IDLE), (_pane("tm-busyproj", "%2"), BUSY),
         (_pane("tm-shellproj", "%3", cmd="zsh"), "")]
PANES = []   # the fake fleet's (pane, capture) pairs; the fixture sets THREE, a test may replace them


@pytest.fixture
def fleet(monkeypatch, tmp_path):
    """A fake fleet (PANES, THREE by default: idle, busy, a shell) and the poller's inbox under tmp_path; returns the inbox."""
    PANES[:] = THREE
    monkeypatch.setattr(fp, "list_panes", lambda: [p for p, _ in PANES])
    monkeypatch.setattr(fp, "capture", lambda pid: dict((p["pane"], cap) for p, cap in PANES)[pid])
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


def _errors(inbox):
    return [line for line in _log(inbox).splitlines() if "dashboard ERROR" in line]


def _sources(inbox):
    """The dashboard reader's view of the two files (GET /api/harness's `sources`)."""
    dashboard_harness._agent_cache.clear()
    return dashboard_harness.build(str(inbox), str(inbox.parent / "projects"), [], [])["sources"]


EXPECTED_LIVE = {"tm-idleproj": {"state": "idle", "idle_min": 60}, "tm-busyproj": {"state": "working", "idle_min": 0},
                 "tm-shellproj": {"state": "exited", "idle_min": 0}}


def test_a_cycle_writes_both_dashboard_files(fleet):
    _cycle()
    assert _errors(fleet) == []
    live = _read(fleet / "dashboard-live.json")
    feed = _read(fleet / "dashboard-feed.json")
    assert live == EXPECTED_LIVE
    # One content basis: the feed is built from this cycle's live map.
    assert set(feed["sessions"]) == set(live)
    for name, row in live.items():
        assert (feed["sessions"][name]["live_state"], feed["sessions"][name]["idle_min"]) == (row["state"], row["idle_min"])
    assert feed["fleet"]["agents_main"] == 2   # the exited pane runs no main agent
    assert not [p for p in os.listdir(fleet) if p.endswith(".tmp")]   # each written by temp file plus rename
    # Readers stay compatible: the dashboard lists the sessions the two files name.
    assert dashboard_harness.shown_names(live, feed) == sorted(live)
    assert (_sources(fleet)["live"], _sources(fleet)["feed"]) == ("ok", "ok")


@pytest.mark.parametrize("blocked,written,source", [("dashboard-feed.json", "dashboard-live.json", "feed"),
                                                    ("dashboard-live.json", "dashboard-feed.json", "live")])
def test_a_dashboard_write_failure_is_logged_not_swallowed(fleet, monkeypatch, blocked, written, source):
    _cycle()   # a good cycle first: both files exist, so a stale one could be served
    real = dashboard_feed.write_feed

    def failing(doc, out):
        if os.path.basename(out) == blocked:
            raise OSError(28, "No space left on device")
        real(doc, out)

    monkeypatch.setattr(dashboard_feed, "write_feed", failing)
    _cycle()
    errors = _errors(fleet)
    assert len(errors) == 1 and f"dashboard ERROR {blocked}: write OSError" in errors[0], _log(fleet)
    assert _log(fleet).rstrip().splitlines()[-1].split(" ", 1)[1].startswith("panes=3")   # the cycle still finished
    assert (fleet / written).is_file()   # one file's failure never skips the other
    # The failed file is gone, so the dashboard reads its source as missing, never last cycle's rows as fresh.
    assert not (fleet / blocked).exists()
    assert _sources(fleet)[source] == "missing"


def test_a_failed_replace_leaves_no_tmp_file(fleet):
    (fleet / "dashboard-feed.json").mkdir()   # os.replace of a file onto a directory fails
    _cycle()
    assert any("dashboard ERROR dashboard-feed.json: write" in e for e in _errors(fleet)), _log(fleet)
    assert not [p for p in os.listdir(fleet) if p.endswith(".tmp")]
    assert _read(fleet / "dashboard-live.json") == EXPECTED_LIVE


def test_a_feed_build_failure_is_logged_and_the_live_file_still_written(fleet, monkeypatch):
    _cycle()
    monkeypatch.setattr(dashboard_feed, "tw", None)   # the usage watcher module is missing
    _cycle()
    assert "dashboard ERROR dashboard-feed.json: build TokenWatchMissing" in _log(fleet)
    assert _read(fleet / "dashboard-live.json") == EXPECTED_LIVE
    assert not (fleet / "dashboard-feed.json").exists()   # last cycle's feed is not served as this cycle's
    assert _sources(fleet)["feed"] == "missing"


def test_a_dry_run_cycle_writes_neither_dashboard_file(fleet):
    _cycle(dry_run=True)
    assert not (fleet / "dashboard-live.json").exists() and not (fleet / "dashboard-feed.json").exists()


@pytest.mark.parametrize("order", [("shell", "busy"), ("busy", "shell")])
def test_a_split_session_keeps_its_busiest_pane(fleet, order):
    caps = {"shell": (_pane("tm-splitproj", "%4", cmd="zsh"), ""), "busy": (_pane("tm-splitproj", "%5"), BUSY)}
    PANES[:] = [caps[k] for k in order]
    _cycle()
    assert _read(fleet / "dashboard-live.json") == {"tm-splitproj": {"state": "working", "idle_min": 0}}


def test_merge_live_row_ranks_waiting_over_working_over_idle_over_exited():
    rows = {}
    for row in ({"state": "exited", "idle_min": 0}, {"state": "idle", "idle_min": 9}, {"state": "idle", "idle_min": 4}):
        fp.merge_live_row(rows, "tm-a", dict(row))
    assert rows == {"tm-a": {"state": "idle", "idle_min": 4}}   # of two idle panes, the shorter idle time
    for row in ({"state": "waiting", "idle_min": 0}, {"state": "working", "idle_min": 0}, {"state": "exited", "idle_min": 0}):
        fp.merge_live_row(rows, "tm-a", dict(row))
    assert rows == {"tm-a": {"state": "waiting", "idle_min": 0}}


@pytest.mark.parametrize("info", [{"dialog": ("norm", "detail"), "busy": False}, {"question": "A or B?", "busy": False}])
def test_a_dialog_or_question_pane_is_waiting(info):
    assert fp.dashboard_live_row(info, {"idle_since": 0.0}, NOW) == {"state": "waiting", "idle_min": 0}
