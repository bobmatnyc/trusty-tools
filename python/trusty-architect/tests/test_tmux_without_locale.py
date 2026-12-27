"""#14005: the dashboard's and the poller's tab-separated tmux answers, read by a process without a UTF-8 locale.

tmux prints `_` for every tab when neither its environment nor `-u` says UTF-8, as under a LaunchAgent. `tmux` on PATH is a script that
imitates this; no real tmux server is asked (tests/smoke_live_sessions.py runs the same against a real one).
"""
import importlib.util
import os
import subprocess

import pytest

import dashboard_fleet as fl
import dashboard_projects as dp

SCRIPTS = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts")
FAKE_TMUX = r"""#!/bin/sh
utf8=
case "${LC_ALL:-${LC_CTYPE:-$LANG}}" in *UTF-8*|*utf-8*|*UTF8*|*utf8*) utf8=1 ;; esac
for a in "$@"; do [ "$a" = -u ] && utf8=1; done
case "$*" in
  *list-sessions*) printf '1792584000 review\n' ;;
  *window_id*) printf 'review\t@1\t%%1\t/work/alpha\tclaude\t0\t1792576800\n' ;;
  *pane_id*) printf 'review\t%%1\tclaude\t11\n' ;;
  *pane_current_path*) printf 'review\t11\t/work/alpha\n' ;;
  *list-panes*) printf 'review\tclaude\n' ;;
  *) exit 1 ;;
esac | if [ -n "$utf8" ]; then cat; else tr '\t' _; fi
"""


@pytest.fixture(autouse=True)
def fp(monkeypatch, tmp_path):
    """fleet-poll.py; the process has LC_ALL=C, the fake tmux on PATH, and one pinned server, so no socket directory is listed."""
    exe = tmp_path / "bin" / "tmux"
    exe.parent.mkdir()
    exe.write_text(FAKE_TMUX)
    exe.chmod(0o755)
    monkeypatch.setenv("PATH", f"{exe.parent}{os.pathsep}{os.environ['PATH']}")
    for name in ("LANG", "LC_CTYPE"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("LC_ALL", "C")
    monkeypatch.setenv("TMUX_SOCKET", str(tmp_path / "no.sock"))
    spec = importlib.util.spec_from_file_location("fleet_poll_no_locale", os.path.join(SCRIPTS, "fleet-poll.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    monkeypatch.setattr(mod, "SOCKET", str(tmp_path / "no.sock"))
    return mod


def test_the_fake_prints_no_tab_without_a_locale():
    argv = ["tmux", "list-panes", "-a", "-F", "#{session_name}\t#{pane_current_command}"]
    assert subprocess.run(argv, capture_output=True, text=True).stdout == "review_claude\n"


def test_an_agent_session_is_found_without_a_locale():
    found = fl.tmux_sessions()
    assert (found, found.partial) == ({"review"}, False)


def test_the_directories_are_read_without_a_locale():
    assert fl.pane_cwds() == {"review": "/work/alpha"}


def test_the_projects_view_s_panes_are_read_without_a_locale():
    panes = dp.tmux_panes()
    assert ([(n, p["path"]) for n, e in panes.items() for p in e["panes"]], panes.partial) == ([("review", "/work/alpha")], False)


def test_the_poller_s_panes_are_read_without_a_locale(fp):
    assert fp.list_panes() == [{"session": "review", "pane": "%1", "cmd": "claude", "active": "11"}]


def answers(panes):
    """A `run` whose list-panes answer is `panes`."""
    return lambda argv, **kw: subprocess.CompletedProcess(argv, 0, panes if "list-panes" in argv else "1792584000 review\n", "")


def test_a_row_without_a_tab_makes_each_dashboard_answer_unread():
    found = fl.tmux_sessions(answers("review_claude\n"))
    assert (found, found.partial) == (set(), True)
    assert fl.server_cwds(answers("review_11_/work/alpha\n")) == ([{}], False)
    assert fl.server_cwds(answers("review\t11\t/work/alpha\n")) == ([{"review": "/work/alpha"}], True)
    panes = dp.tmux_panes(answers("review_@1_%1_/work/alpha_claude_0_1792576800\n"))
    assert (panes, panes.partial) == ({}, True)


def test_a_row_without_a_tab_is_a_tmux_error_for_the_poller(fp, monkeypatch):
    rows = {None: "tm-a_%1_claude_11\n", "tm-ws-a": "tm-b\t%1\tclaude\t11\n"}
    logged = []
    monkeypatch.setattr(fp, "tmux", lambda *a, server=None: rows[server])
    monkeypatch.setattr(fp, "log", lambda msg, dry_run=False: logged.append(msg))
    with pytest.raises(fp.TmuxError, match="without a tab"):
        fp.list_panes()
    monkeypatch.setattr(fp, "SOCKET", "")
    monkeypatch.setattr(fp, "workspace_servers", lambda *a: ["tm-ws-a"])
    rows.update({None: rows["tm-ws-a"], "tm-ws-a": rows[None]})
    assert [p["session"] for p in fp.list_panes()] == ["tm-b"]
    assert "tm-ws-a" in logged[0] and "without a tab" in logged[0]
