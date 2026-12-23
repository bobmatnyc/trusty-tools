"""Tests for scripts/start-fleet-poll.sh against a fake `tmux` first on PATH,
so no tmux server is reached. `tm fleet init` reads the script's exit status:
a failed `new-session` must exit 1, never 0 (#8436 P4 fix)."""
import os
import subprocess
import time

SCRIPT = os.path.join(
    os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
    "scripts", "start-fleet-poll.sh")

# $1 is the tmux subcommand; each call is logged, one argv per line.
# new-session also saves its last argument, the session command, unsplit.
FAKE_TMUX = """#!/bin/sh
echo "$*" >> "{log}"
case "$1" in
  has-session) exit 1 ;;
  new-session) for a; do last=$a; done; printf %s "$last" > "{log}.cmd"; {new_session} ;;
esac
exit 0
"""


def _run(tmp_path, new_session, extra_env=None, args=()):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    log = tmp_path / "tmux.log"
    fake = bin_dir / "tmux"
    fake.write_text(FAKE_TMUX.format(log=log, new_session=new_session))
    fake.chmod(0o755)
    env = {k: v for k, v in os.environ.items()
           if k not in ("TMUX", "TMUX_SOCKET", "TMUX_PANE")}
    env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
    env["ARCHITECT_POLL_SESSION"] = "arch-test-poll"
    env.update(extra_env or {})
    out = subprocess.run(["bash", SCRIPT, *args], env=env, capture_output=True,
                         text=True, timeout=30)
    return out, log.read_text().splitlines()


def test_a_failing_new_session_exits_1(tmp_path):
    out, calls = _run(tmp_path, "echo 'no server' >&2; exit 1")
    assert out.returncode == 1, out
    assert "failed to start: arch-test-poll" in out.stderr
    assert "started" not in out.stdout
    assert [c.split()[0] for c in calls] == ["has-session", "new-session"]


def test_a_successful_new_session_exits_0(tmp_path):
    out, calls = _run(tmp_path, "exit 0")
    assert out.returncode == 0, out
    assert "started: arch-test-poll" in out.stdout
    assert calls[-1].startswith("new-session -d -s arch-test-poll")


def test_the_context_bar_reaches_the_poller(tmp_path):
    """#9997: the owner sets the bar for the poller through these two names."""
    out, calls = _run(tmp_path, "exit 0", {"CONTEXT_BAR_TOKENS": "300000",
                                            "CONTEXT_WINDOW_TOKENS": "200000"})
    assert out.returncode == 0, out
    assert "-e CONTEXT_BAR_TOKENS=300000" in calls[-1]
    assert "-e CONTEXT_WINDOW_TOKENS=200000" in calls[-1]


def test_the_session_runs_the_supervisor_which_restarts_a_stalled_poller(tmp_path):
    """#11844: the session command is poll-supervise.sh, so a fresh install
    gets the hang watchdog. The command is checked before it runs, so a script
    that still starts fleet-poll.py directly fails here and never runs it."""
    out, _ = _run(tmp_path, "exit 0", args=("--interval", "30"))
    assert out.returncode == 0, out
    cmd = (tmp_path / "tmux.log.cmd").read_text()
    assert cmd.startswith("bash ") and "/scripts/poll-supervise.sh' --interval 30" in cmd, cmd
    # Run the session command with a stub poller and a state file 100 s old.
    state = tmp_path / "poll-state.json"
    state.write_text("{}")
    old = time.time() - 100
    os.utime(state, (old, old))
    log = tmp_path / "poll.log"
    env = dict(os.environ, POLL_STATE_FILE=str(state), POLL_LOG=str(log),
               POLL_CMD="sleep 4324", POLL_MATCH="sleep 4324", POLL_STALE_S="2",
               POLL_SUPERVISE_TICK="1", POLL_SUPERVISE_MAX_TICKS="3")
    r = subprocess.run(["sh", "-c", cmd], env=env, cwd=tmp_path, timeout=60,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)  # orphans must not hold a pipe
    text = log.read_text()
    assert r.returncode == 0, text
    assert "interval=30s" in text and "state stale" in text, text
    assert text.count("started poller") >= 2, text
