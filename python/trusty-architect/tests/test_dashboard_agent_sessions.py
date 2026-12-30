"""#14005: what makes a tmux session a live agent session (is_agent_pane), whatever its name, and that every view counts it.

Every tmux answer is a function given to the code; no test asks a real tmux server.
"""
import subprocess

import pytest

import dashboard_fleet as fl
import dashboard_harness as dh
import dashboard_harness_base as base

NOW = 1792584000


@pytest.fixture(autouse=True)
def _one_server(monkeypatch, tmp_path):
    monkeypatch.setenv("TMUX_SOCKET", str(tmp_path / "no.sock"))   # pins one server: no socket directory is listed


def tmux(panes, listing_fails=False):
    """A tmux whose sessions are the (session, foreground command) pairs of `panes`."""
    def run(argv, **kw):
        if "list-panes" in argv:
            if listing_fails:
                return subprocess.CompletedProcess(argv, 1, "", "server exited unexpectedly")
            return subprocess.CompletedProcess(argv, 0, "".join(f"{s}\t{c}\n" for s, c in panes), "")
        return subprocess.CompletedProcess(argv, 0, "".join(f"{NOW} {s}\n" for s in dict(panes)), "")
    return run


@pytest.mark.parametrize("command", ["claude", "Claude", "claude-code", "2.1.50", "codex", "tcode", "tm", "trusty-mpm"])
def test_an_agent_session_counts_without_the_tm_prefix(command):
    found = fl.tmux_sessions(tmux([("review", command), ("tm-a", "claude")]))
    assert (found, found.partial, found.created["review"]) == ({"review", "tm-a"}, False, NOW)
    assert set(fl.fleet_status([], [], found, None, NOW)["sessions"]) == {"review", "tm-a"}
    assert list(dh.fleet_names([], found, None, NOW)[0]) == ["review", "tm-a"]


@pytest.mark.parametrize("command", ["zsh", "bash", "sh", "-zsh", "fish", "vim", "python3", "node", "tmux", "atm", "tms", ""])
def test_a_plain_shell_pane_is_no_agent_session(command):
    found = fl.tmux_sessions(tmux([("scratch", command), ("tm-a", "claude")]))
    assert found == {"tm-a"}
    assert "scratch" not in fl.fleet_status([], [], found, None, NOW)["sessions"]


def test_one_agent_pane_beside_shells_is_enough():
    assert fl.tmux_sessions(tmux([("review", "zsh"), ("review", "claude"), ("scratch", "zsh")])) == {"review"}


def test_a_session_tm_made_counts_whatever_its_pane_runs():
    assert fl.tmux_sessions(tmux([("tm-a", "zsh")])) == {"tm-a"}


def test_names_that_could_not_be_judged_make_the_answer_partial():
    found = fl.tmux_sessions(tmux([("review", "claude"), ("tm-a", "claude")], listing_fails=True))
    assert (found, found.partial) == ({"tm-a"}, True)


def test_a_session_name_with_spaces_and_an_old_answer_without_a_time():
    assert base.tmux_sessions(tmux([("my review", "claude")])) == {"my review"}
    found = base.tmux_sessions(lambda argv, **kw: subprocess.CompletedProcess(argv, 0, "tm-a\n", ""))
    assert (found, found.created) == ({"tm-a"}, {"tm-a": 0})


def test_the_architect_s_poller_is_a_helper_and_no_managed_session():
    found = fl.tmux_sessions(tmux([(fl.POLLER, "bash"), ("tm-a", "claude")]))
    fleet = fl.fleet_status([], [], found, None, NOW)
    assert (fleet["count"], fleet["sessions"][fl.POLLER]["helper"], fleet["sessions"][fl.POLLER]["managed"]) == (2, True, False)
    assert list(dh.fleet_names([], found, None, NOW)[0]) == ["tm-a"]
    gone = fl.fleet_status([{"name": fl.POLLER}], [], set(), None, NOW)
    assert (gone["count"], gone["sessions"]) == (0, {})   # listed only while tmux has it
