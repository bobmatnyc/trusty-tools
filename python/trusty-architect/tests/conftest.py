"""Tests never write the live dashboard store: fleet-poll's exited step reads DASHBOARD_ROOT."""
import os
import sys

import pytest

# #10161: modules live in scripts/ beside tests/ (shipped) or beside this file (prototype)
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts"))


@pytest.fixture(autouse=True)
def _inbox_bin_stand_in(tmp_path_factory, monkeypatch):
    """#13477: pm-notify.sh execs trusty-architect-inbox from PATH; with no Rust build here the
    stand-in (tests/fake_inbox_bin.py) is first on PATH under that name."""
    bindir = tmp_path_factory.mktemp("inbox-bin")
    os.symlink(os.path.join(os.path.dirname(os.path.abspath(__file__)), "fake_inbox_bin.py"),
               bindir / "trusty-architect-inbox")
    monkeypatch.setenv("PATH", f"{bindir}{os.pathsep}{os.environ.get('PATH', '')}")


@pytest.fixture(autouse=True)
def _scratch_dashboard_root(tmp_path_factory, monkeypatch):
    monkeypatch.setenv("DASHBOARD_ROOT", str(tmp_path_factory.mktemp("dashroot")))


@pytest.fixture(autouse=True)
def _no_triage_model_call(monkeypatch):
    """Cycle tests never reach the Haiku gate; the triage tests inject their own runner."""
    monkeypatch.setenv("TRIAGE_HAIKU", "off")


@pytest.fixture(autouse=True)
def _triage_log_in_tmp(tmp_path, monkeypatch):
    """No test appends to the live inbox/triage.jsonl; the guard test fails if one does."""
    monkeypatch.setenv("TRIAGE_LOG", str(tmp_path / "triage.jsonl"))


@pytest.fixture(autouse=True)
def _il_scheduler_isolated(tmp_path, monkeypatch):
    """The poller's IL steps (il-cron, ctx-watch) never read the live schedule or write live state."""
    monkeypatch.setenv("IL_SCHEDULE", str(tmp_path / "no-il-schedule.json"))
    monkeypatch.delenv("ARCHITECT_INBOX_DIR", raising=False)   # ctx-watch's own state lands in tmp too
    monkeypatch.setenv("SUPERVISOR_INBOX_DIR", str(tmp_path))
    monkeypatch.setenv("IL_CRON_STATE", str(tmp_path / "il-cron-state.json"))
    monkeypatch.setenv("CTX_PROXY_LOG", str(tmp_path / "ctx-proxy.jsonl"))
    monkeypatch.setenv("CTX_CYCLE_JSONL", str(tmp_path / "ctx-cycle.jsonl"))


@pytest.fixture(autouse=True)
def _no_caller_architect_session(monkeypatch):
    """The caller's ARCHITECT_SESSION never renames the Architect in a test (#10161); a test sets its own."""
    monkeypatch.delenv("ARCHITECT_SESSION", raising=False)


@pytest.fixture(autouse=True)
def _no_caller_task_mode(monkeypatch, tmp_path_factory):
    """#11101, #12897: neither the caller's TASK_TAG_MODE nor the operator's tm config.toml (`[pm] task_ref_mode`)
    turns a test's Task check or WIP cap into refuse mode; a test that wants a mode writes its own file.
    #13308: the default is now refuse, so the stand-in file sets warn explicitly; test_task_tag.py checks the default."""
    monkeypatch.delenv("TASK_TAG_MODE", raising=False)
    import task_tag
    cfg = tmp_path_factory.mktemp("tm-config") / "config.toml"
    cfg.write_text('[pm]\ntask_ref_mode = "warn"\n', encoding="utf-8")
    monkeypatch.setattr(task_tag, "config_file", lambda: str(cfg))
    # #12289: mode() reads <ROOT>/local/task-mode; a checkout's own file never sets a test's mode.
    monkeypatch.setattr(task_tag, "ROOT", str(tmp_path_factory.mktemp("task-mode-root")))


@pytest.fixture(autouse=True)
def _wake_alert_in_tmp(tmp_path, monkeypatch):
    """No test writes or clears the live inbox/pm-wake-alert.json (D39)."""
    monkeypatch.setenv("PM_WAKE_ALERT", str(tmp_path / "pm-wake-alert.json"))


@pytest.fixture(autouse=True)
def _no_live_project_registry(tmp_path_factory, monkeypatch):
    """#10571: the Projects view never reads the operator's live tm registry; a test that wants one writes its own."""
    monkeypatch.setenv("TRUSTY_MPM_ROOT", str(tmp_path_factory.mktemp("mpmroot")))


@pytest.fixture(autouse=True)
def _owner_provenance_files_in_tmp(tmp_path, monkeypatch):
    """#10780: no test reads or appends to the live owner-turn record or relay-provenance log."""
    monkeypatch.setenv("ARCHITECT_OWNER_TURNS", str(tmp_path / "owner-turns.jsonl"))
    monkeypatch.setenv("ARCHITECT_RELAY_LOG", str(tmp_path / "relay-provenance.jsonl"))
    monkeypatch.setenv("ARCHITECT_IL", str(tmp_path / "no-architect-il"))   # #10960: the supersession ledgers


@pytest.fixture(autouse=True)
def _no_live_tm_health(monkeypatch):
    """PR-B2: no cycle test dials the operator's tm socket; test_fleet_poll_deps.py injects its readings."""
    monkeypatch.setenv("TM_HEALTH", "off")


@pytest.fixture(autouse=True)
def _no_daily_ledger_check(monkeypatch):
    """#14005: no poller test asks the operator's tmux servers or reads a real ledger; test_il_check.py turns it on over a fake."""
    monkeypatch.setenv("IL_CHECK", "off")


@pytest.fixture(autouse=True)
def _dashboard_feed_reads_no_live_usage(tmp_path, monkeypatch):
    """#13273: each poll cycle builds dashboard-feed.json (into SUPERVISOR_INBOX_DIR, set above); in a test that build
    never scans the operator's transcripts, session registry or usage files."""
    import dashboard_feed
    import token_watch
    monkeypatch.setattr(dashboard_feed, "EXTRA_BASES", ())
    for name, leaf in (("TRANSCRIPT_BASE", "no-transcripts"), ("SESSIONS_DIR", "no-sessions"),
                       ("STATE_PATH", "no-token-watch-state.json"), ("HOURLY_PATH", "no-token-hourly.jsonl")):
        monkeypatch.setattr(token_watch, name, str(tmp_path / leaf))
