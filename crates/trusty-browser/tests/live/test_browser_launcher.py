"""scripts/sandbox_browser_daemon.sh starts no broker that could reach the owner's, and ends the one it started (#14102).

What: `TestRefusals` and `test_the_environment_is_built_new` start no broker. `TestStandIn` runs a stand-in, a small
Python program that binds the broker's four socket names and nothing else, to show the stop, its proof and exit codes.
Run: scripts/sandbox_browser_daemon_selftest.sh [-k "not StandIn"]
Test: `TestRefusals`, `test_the_environment_is_built_new`, `TestStandIn`.
"""

import os
import re
import signal
import socket
import subprocess
import sys
from pathlib import Path

import pytest

from sandbox import BANNER, Sandbox, table, until
from stack import BROKER_LAUNCHER
from install_paths import install_file_path  # after stack.py, which adds scripts/lib to the path

# The longest stop by the limits the script's header states: TERM 10 s and KILL 5 s, each up to 1 s more for whole
# seconds, so 17 s. On top, 10 s for what has no limit there: the 0.5 s round a signal waits for and some twenty short
# programs.
STEPS = re.search(r"Stop: TERM, (\d+) s, KILL, (\d+) s", BROKER_LAUNCHER.read_text())
STOP_LONGEST = sum(int(seconds) + 1 for seconds in STEPS.groups())
STOP_WAIT = STOP_LONGEST + 10

STAND_IN = f"""#!{sys.executable}
# {BANNER}
import os, signal, socket, sys, time
mode = {{mode!r}}
if mode == "ends":
    sys.exit(0)
if mode == "stubborn":
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
held = [socket.socket(socket.AF_UNIX) for _ in range(4)]
for sock, name in zip(held, ("service", "agent", "enrollment", "operator")):
    sock.bind(f"{{{{sys.argv[2]}}}}/{{{{name}}}}.sock")
with open(f"{{{{sys.argv[2]}}}}/environment", "w") as out:
    out.write("\\n".join(f"{{{{k}}}}={{{{v}}}}" for k, v in os.environ.items()))
time.sleep(60)
"""


@pytest.fixture
def box():
    made = Sandbox()
    made.browser_bin.write_text(f"#!/bin/sh\n# {BANNER}\nexit 9\n")
    made.browser_bin.chmod(0o700)
    try:
        yield made
    finally:
        made.remove()


def command(box, *more):
    return ["/bin/bash", str(BROKER_LAUNCHER), "--bin", str(box.browser_bin), "--dir", str(box.root), *more]


def ask(args, **env):
    return subprocess.run(args, env={"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", **env}, capture_output=True, text=True,
                          timeout=30)


def test_the_environment_is_built_new(box):
    done = ask(command(box, "--dry-run"), HOME=str(Path.home()), OPENROUTER_API_KEY="invented", TRUSTY_X="invented")
    assert done.returncode == 0, done.stderr
    shown = [line.partition(": env ")[2] for line in done.stdout.splitlines() if ": env " in line]
    assert sorted(shown) == sorted([
        f"HOME={box.home}", f"CFFIXED_USER_HOME={box.home}", f"TMPDIR={box.tmp}", "PATH=/usr/bin:/bin",
        "LANG=en_US.UTF-8", "TRUSTY_SANDBOX=1", "TRUSTY_BROWSER_TEST_SEAMS=1"])
    # The argv the native host requires of the broker (src/peer_darwin.rs `service_argv_ok`).
    assert done.stdout.endswith(f": argv {box.browser_bin} --state {box.state} serve\n")
    assert not (box.root / "broker.pid").exists()


def live_socket(box):
    sock = socket.socket(socket.AF_UNIX)
    sock.bind(str(box.state / "agent.sock"))
    sock.listen()
    return sock


def move(path, target):
    path.rmdir()
    path.symlink_to(target)


def write(path, text=""):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


class TestRefusals:
    @pytest.mark.parametrize("spoil, message", [
        (live_socket, "agent.sock already exists"),
        (lambda box: write(box.root / "broker.pid", "4242\n"), "broker.pid already exists"),
        (lambda box: move(box.state, Path.home()), "state is no folder inside"),
        (lambda box: move(box.home, Path.home()), "home is no folder inside"),
        (lambda box: write(box.home / ".env.local"), ".env.local would be loaded"),
        (lambda box: write(box.root / ".env.local"), ".env.local would be loaded"),
        (lambda box: write(Path(install_file_path(str(box.home)))), "install.toml already exists"),
        (lambda box: box.browser_bin.write_text("a release build"), "would open the login Keychain"),
        (lambda box: box.browser_bin.unlink(), "not an executable file"),
    ])
    def test_an_unsafe_folder_is_refused(self, box, spoil, message):
        held = spoil(box)
        done = ask(command(box))
        assert (done.returncode, "started" in done.stdout) == (1, False) and message in done.stderr, done
        del held

    @pytest.mark.parametrize("folder, message", [
        (Path.home(), "the real home or an ancestor"),
        (Path.home().parent, "system directory"),
        (Path.home() / "Library", "lies in the real home"),
        (Path(str(Path.home() / "Library").replace("/Users/", "/users/")), "lies in the real home"),
        (Path("/tmp"), "system directory"),
        (Path("/nowhere"), "empty"),
    ])
    @pytest.mark.parametrize("option", ["--dir", "--stop"])
    def test_the_real_home_is_refused(self, box, option, folder, message):
        # HOME says otherwise: the password database decides.
        done = ask([*command(box)[:4], option, str(folder)], HOME=str(box.home))
        assert done.returncode == 1 and message in done.stderr, done

    def test_a_home_outside_the_folder_is_refused(self, box):
        done = ask(command(box, "--home", str(Path.home())))
        assert done.returncode == 1 and "is no folder inside" in done.stderr, done

    def test_a_stop_signals_no_process_it_cannot_name(self, box):
        stop = ["/bin/bash", str(BROKER_LAUNCHER), "--stop", str(box.root)]
        assert "no marker" in ask(stop).stderr
        write(box.root / ".trusty-sandbox", "sandbox_browser_daemon\n")
        for text, message in (("", "names no pid"), ("-1", "names no pid"), ("1", "names no pid"),
                              (str(os.getpid()), "is not the broker of")):
            write(box.root / "broker.pid", text + "\n")
            done = ask(stop)
            assert done.returncode == 1 and message in done.stderr, done
            assert (box.root / "broker.pid").exists()


class TestStandIn:
    @pytest.fixture
    def start(self, box):
        started = []

        def run(mode, through=(), **env):
            box.browser_bin.write_text(STAND_IN.format(mode=mode))
            with open(box.logs / "broker.log", "wb") as log:
                started.append(subprocess.Popen([*through, *command(box)], stdout=log, stderr=log, stdin=subprocess.DEVNULL,
                                                env=box.environment(OPENROUTER_API_KEY="invented", **env)))
            return started[-1]
        yield run
        ask(["/bin/bash", str(BROKER_LAUNCHER), "--stop", str(box.root)])
        for proc in started:
            proc.kill()
            proc.wait()

    def served(self, box):
        until("the stand-in", 20, lambda: "started trusty-browser pid" in (box.logs / "broker.log").read_text())
        return int((box.root / "broker.pid").read_text())

    def gone(self, box, pid):
        return pid not in {key[0] for key in table()} and not (box.root / "broker.pid").exists()

    @pytest.mark.parametrize("mode", ["polite", "stubborn"])
    @pytest.mark.parametrize("sign", [signal.SIGTERM, signal.SIGHUP])
    def test_a_stop_answers_0_once_the_pid_is_gone(self, box, start, mode, sign):
        launcher = start(mode)
        pid = self.served(box)
        until("its environment", 5, (box.state / "environment").exists)
        given = (box.state / "environment").read_text().split("\n")
        assert "TRUSTY_SANDBOX=1" in given and f"HOME={box.home}" in given and "invented" not in str(given)
        launcher.send_signal(sign)
        assert launcher.wait(timeout=STOP_WAIT) == 0 and self.gone(box, pid)

    def test_a_slow_host_does_not_stretch_the_stop(self, box, start):
        """The limits are clock time. 100 rounds with this `ps`, instead of 10 s, would take more than 40 s."""
        slow = box.root / "slow"
        slow.mkdir()
        write(slow / "ps", '#!/bin/sh\n/bin/sleep 0.3\nexec /bin/ps "$@"\n')
        (slow / "ps").chmod(0o700)
        launcher = start("stubborn", PATH=f"{slow}:/usr/bin:/bin")
        pid = self.served(box)
        launcher.terminate()
        assert launcher.wait(timeout=STOP_WAIT) == 0 and self.gone(box, pid)

    def test_a_broker_that_never_serves_is_a_failure(self, box, start):
        assert start("ends").wait(timeout=30) == 1
        assert not (box.root / "broker.pid").exists()

    def test_a_broker_that_ends_by_itself_is_a_failure(self, box, start):
        launcher = start("polite")
        pid = self.served(box)
        os.kill(pid, signal.SIGKILL)
        assert launcher.wait(timeout=STOP_WAIT) == 1 and self.gone(box, pid)

    def test_a_killed_caller_ends_the_broker(self, box, start):
        # The shell is the caller; the second command keeps it from becoming the launcher itself.
        caller = start("polite", ["/bin/sh", "-c", '"$@"; exit 0', "caller"])
        pid = self.served(box)
        caller.kill()
        caller.wait()
        until("the broker to end with its caller", STOP_WAIT, lambda: self.gone(box, pid))

    def test_a_killed_launcher_leaves_a_broker_that_stop_ends(self, box, start):
        launcher = start("polite")
        pid = self.served(box)
        launcher.kill()
        launcher.wait()
        assert not self.gone(box, pid)
        assert ask(["/bin/bash", str(BROKER_LAUNCHER), "--stop", str(box.root)]).returncode == 0
        assert self.gone(box, pid)
