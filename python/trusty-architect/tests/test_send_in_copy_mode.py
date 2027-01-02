"""#14264: a message to or from the Architect reaches a pane that is scrolled up (tmux copy mode).

Why: `send-keys` into a pane in copy mode runs the characters as copy-mode commands. Each `g f F t T`
opens one tmux prompt ("(goto line)", "(jump to forward)") in the SENDER's window, the sender blocks,
and the text is lost.
What: a real tmux server on a private socket (`-S` in a temp dir, `-f /dev/null`, no TMUX), two
sessions that each draw a Claude Code input box and log what is submitted, and one attached client
per session whose output shows any prompt. While a script or the poller sends, a thread keeps the
receiving pane in copy mode, so the text and the Enter both meet it. A `sleep` first on PATH makes
each wait of a script SLEEP_S long: short, but real, because tmux and the box need time to draw.
Every wait is bounded, and the server is killed at the end of each test.
"""
import os
import pty
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

import pytest

SCRIPTS = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts")
UTF8 = "en_US.UTF-8" if sys.platform == "darwin" else "C.UTF-8"
ARCHITECT, PM = "tm-architect", "tm-scrolled"
# Every one of g f F t T is a copy-mode command that opens a prompt.
TEXT = "[Ada Architect 13:18Z] Architect answer: get the Fix from the Tag, then stop (basis: gate F)"
# #13308: relay.sh refuses a task-assign relay with no ledger `Task: <id>` token (task_tag.IL_REF_RE).
TASK = "Task: zz-T0x@0101"
RELAY_TEXT = f"{TEXT} {TASK}"
PROMPTS = ("(goto line)", "(jump")
LIMIT_S = 25   # one send; an unfixed sender blocks on its first prompt
SLEEP_S = 0.2  # each shell `sleep`; longer than KeepScrolled's 0.1 s, so the Enter still meets copy mode

# Draws a scrollback and an input box; Enter logs and clears the box, BSpace deletes.
BOX = r'''
import os, sys, tty
tty.setraw(0)
for i in range(80):
    sys.stdout.write("line %d\r\n" % i)
rule, text = "\u2500" * 60, ""
while True:
    sys.stdout.write("\x1b[H\x1b[2Jdone\r\n" + rule + "\r\n\u276f " + text + "\r\n" + rule + "\r\n  footer")
    sys.stdout.write("\x1b[3;%dH" % (3 + len(text)))
    sys.stdout.flush()
    for ch in os.read(0, 4096).decode("utf-8", "replace"):
        if ch == "\r":
            with open(sys.argv[1], "a") as f:
                f.write(text + "\n")
            text = ""
        elif ch == "\x7f":
            text = text[:-1]
        else:
            text += ch
'''

pytestmark = pytest.mark.skipif(not shutil.which("tmux"), reason="tmux is not installed")


class Server:
    """A private tmux server with the Architect's session and a PM's."""

    def __init__(self, root):
        self.root, self.sock = root, os.path.join(root, "s")
        self.env = {k: v for k, v in os.environ.items() if k not in ("TMUX", "TMUX_PANE", "TMUX_SOCKET")}
        self.env.update(LC_ALL=UTF8, TERM="xterm-256color")
        sleep = os.path.join(root, "bin", "sleep")
        os.mkdir(os.path.dirname(sleep))
        with open(sleep, "w") as f:
            f.write(f"#!/bin/sh\nexec /bin/sleep {SLEEP_S}\n")
        os.chmod(sleep, 0o755)
        self.env["PATH"] = os.path.dirname(sleep) + os.pathsep + self.env.get("PATH", os.defpath)
        self.panes, self.seen, self.clients = {}, {}, []
        box = os.path.join(root, "box.py")
        with open(box, "w") as f:
            f.write(BOX)
        for s in (ARCHITECT, PM):
            self.tmux("new-session", "-d", "-s", s, "-x", "200", "-y", "24",
                      f"{sys.executable} {box} {self.log(s)}")
            self.panes[s] = self.tmux("display-message", "-p", "-t", f"={s}:", "#{pane_id}").strip()
            self.attach(s)
        for s in (ARCHITECT, PM):
            self.until(lambda s=s: "❯" in self.tmux("capture-pane", "-p", "-t", self.panes[s]), "the box is drawn")

    def log(self, s):
        return os.path.join(self.root, s + ".log")

    def tmux(self, *args):
        r = subprocess.run(["tmux", "-u", "-S", self.sock, "-f", "/dev/null", *args], env=self.env,
                           capture_output=True, text=True, timeout=10)
        assert r.returncode == 0, (args, r.stderr)
        return r.stdout

    def attach(self, s):
        """A client on session `s`; self.seen[s] collects what it shows, prompts included."""
        master, slave = pty.openpty()
        self.clients.append((subprocess.Popen(
            ["tmux", "-u", "-S", self.sock, "attach-session", "-t", f"={s}"], env=self.env,
            stdin=slave, stdout=slave, stderr=slave, start_new_session=True), master))
        os.close(slave)
        self.seen[s] = b""

        def pump():
            try:
                while chunk := os.read(master, 65536):
                    self.seen[s] += chunk
            except OSError:
                pass   # the client is gone
        threading.Thread(target=pump, daemon=True).start()
        self.until(lambda: self.tmux("list-clients", "-t", f"={s}").strip(), "the client is attached")

    def until(self, ready, what):
        end = time.monotonic() + 10
        while not ready():
            assert time.monotonic() < end, f"timed out: {what}"
            time.sleep(0.05)

    def in_mode(self, s):
        return self.tmux("display-message", "-p", "-t", self.panes[s], "#{pane_in_mode}").strip() == "1"

    def scroll(self, s):
        self.tmux("copy-mode", "-t", self.panes[s])
        assert self.in_mode(s)

    def inside(self, s):
        """The environment of a command run inside session `s`'s pane."""
        return dict(self.env, TMUX=f"{self.sock},0,0", TMUX_PANE=self.panes[s], TMUX_SOCKET=self.sock)

    def submitted(self, s):
        return open(self.log(s)).read().splitlines() if os.path.exists(self.log(s)) else []

    def prompts(self):
        return [(s, p) for s, out in self.seen.items() for p in PROMPTS if p.encode() in out]

    def close(self):
        subprocess.run(["tmux", "-S", self.sock, "kill-server"], env=self.env, capture_output=True, timeout=10)
        for proc, master in self.clients:
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
            os.close(master)


@pytest.fixture
def server():
    root = tempfile.mkdtemp(prefix="cm", dir="/tmp")   # short: a socket path is capped near 104 bytes
    srv = None
    try:
        srv = Server(root)
        yield srv
    finally:
        if srv:
            srv.close()
        shutil.rmtree(root, ignore_errors=True)


class KeepScrolled:
    """Keeps the receiving pane in copy mode for the whole send, as a reader who scrolls back up."""

    def __init__(self, srv, s):
        self.srv, self.s, self.stop = srv, s, threading.Event()
        srv.scroll(s)

    def _run(self):
        while not self.stop.wait(0.1):
            subprocess.run(["tmux", "-S", self.srv.sock, "copy-mode", "-t", self.srv.panes[self.s]],
                           env=self.srv.env, capture_output=True, timeout=10)

    def __enter__(self):
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    def __exit__(self, *_):
        self.stop.set()
        self.thread.join(timeout=15)


def run(srv, argv, env):
    """(exit code, output); a sender still blocked after LIMIT_S is ("blocked", output)."""
    proc = subprocess.Popen(argv, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                            start_new_session=True)
    try:
        out, _ = proc.communicate(timeout=LIMIT_S)
        return proc.returncode, out
    except subprocess.TimeoutExpired:
        os.killpg(proc.pid, 9)
        return "blocked", proc.communicate()[0]


def check(srv, receiver, text, result):
    time.sleep(0.3)   # the clients draw a late prompt
    got = {"result": result[0], "prompts": srv.prompts(), "submitted": srv.submitted(receiver)}
    assert got == {"result": 0, "prompts": [], "submitted": [text]}, result[1]


@pytest.mark.parametrize("sender,receiver", [(PM, ARCHITECT), (ARCHITECT, PM)],
                         ids=["to-the-architect", "from-the-architect"])
@pytest.mark.parametrize("script", ["relay", "rc-lib"])
def test_a_script_reaches_a_scrolled_up_pane_and_opens_no_prompt(server, tmp_path, sender, receiver, script):
    env = dict(server.inside(sender), ARCHITECT_INBOX_DIR=str(tmp_path / "inbox"),
               TRUSTY_MPM_CONFIG_DIR=str(tmp_path / "cfg"))
    if script == "relay":
        text, argv = RELAY_TEXT, ["bash", os.path.join(SCRIPTS, "relay.sh"), receiver, RELAY_TEXT]
    else:   # rc-disconnect.sh, session-relaunch.sh, fleet-restart.sh and usage-probe.sh type through it
        text = "/rename the-Fleet-gate"
        argv = ["bash", "-c", f's={receiver}; t="=$s:"; log() {{ echo "$1"; }}; . "$1"; rc_send_cmd "$2"', "sh",
                os.path.join(SCRIPTS, "rc-lib.sh"), text]
    with KeepScrolled(server, receiver):
        result = run(server, argv, env)
    check(server, receiver, text, result)


POLL = """
import importlib.util, sys
sys.path.insert(0, sys.argv[1])
spec = importlib.util.spec_from_file_location("fp", sys.argv[1] + "/fleet-poll.py")
fp = importlib.util.module_from_spec(spec); spec.loader.exec_module(fp)
fp.self_clear_running = lambda root: False
fp.ALERTS = "/tmp/gate-Fleet-Tags.jsonl"
print(fp.wake(3, [{"session": "tm-architect", "pane": sys.argv[2], "cmd": "claude", "active": "11"}], False))
"""


def test_the_poller_wakes_a_scrolled_up_architect_and_opens_no_prompt(server, tmp_path):
    env = dict(server.env, TMUX_SOCKET=server.sock, ARCHITECT_INBOX_DIR=str(tmp_path / "inbox"))
    with KeepScrolled(server, ARCHITECT):
        code, out = run(server, [sys.executable, "-c", POLL, SCRIPTS, server.panes[ARCHITECT]], env)
    sent = server.submitted(ARCHITECT)
    assert (code, server.prompts(), len(sent)) == (0, [], 1), (out, sent)
    assert sent[0].endswith("3 new alerts -> /tmp/gate-Fleet-Tags.jsonl"), sent
    assert out.strip() == f"sent to {server.panes[ARCHITECT]}", out


SEND = """
import importlib.util, sys
sys.path.insert(0, sys.argv[1])
spec = importlib.util.spec_from_file_location("fp", sys.argv[1] + "/fleet-poll.py")
fp = importlib.util.module_from_spec(spec); spec.loader.exec_module(fp)
fp.self_clear_running = lambda root: False
for keys in (["-l", sys.argv[3]], ["Enter"]):
    fp.send_to_architect(sys.argv[2], *keys)
"""


@pytest.mark.parametrize("end", [";", "\\;", ";;"], ids=["semicolon", "escaped", "double"])
@pytest.mark.parametrize("sender", ["relay", "rc-lib", "poller"])
def test_a_final_semicolon_arrives_and_no_text_runs_as_a_tmux_command(server, tmp_path, sender, end):
    task = f" {TASK}" if sender == "relay" else ""   # #13308: mid-text, so the final `{end}` stays last
    text = f"[Ada Architect 13:18Z] stop{task} ; kill-session -t =tm-scrolled: ; then stop{end}"
    env = dict(server.inside(PM), ARCHITECT_INBOX_DIR=str(tmp_path / "inbox"),
               TRUSTY_MPM_CONFIG_DIR=str(tmp_path / "cfg"))
    argv = {"relay": ["bash", os.path.join(SCRIPTS, "relay.sh"), ARCHITECT, text],
            "rc-lib": ["bash", "-c", f't="={ARCHITECT}:"; log() {{ echo "$1"; }}; . "$1"; rc_send_cmd "$2"', "sh",
                       os.path.join(SCRIPTS, "rc-lib.sh"), text],
            "poller": [sys.executable, "-c", SEND, SCRIPTS, server.panes[ARCHITECT], text]}[sender]
    check(server, ARCHITECT, text, run(server, argv, env))
    assert server.tmux("list-sessions", "-F", "#{session_name}").split() == [ARCHITECT, PM]


@pytest.mark.parametrize("skill", ["architect-tmux-ops", "tm-fleet-check"])
def test_the_by_hand_send_a_skill_shows_delivers_a_final_semicolon(server, skill):
    with open(os.path.join(os.path.dirname(SCRIPTS), "skills", skill + ".md"), encoding="utf-8") as f:
        doc = f.read()
    shown = re.search(r"tmux (copy-mode -q -t '=<session>:' \\; send-keys -t '=<session>:' -l )'[^']*'", doc)
    rule = re.search(r"write a final `;` in the text as `([^`]+)`", " ".join(doc.split()))
    assert shown and rule, f"{skill} does not say how to type a final ;"
    typed = f"tmux -S '{server.sock}' " + shown[1].replace("<session>", ARCHITECT)
    result = run(server, ["bash", "-c", f"{typed}'{TEXT}{rule[1]}'"], server.env)
    server.tmux("send-keys", "-t", server.panes[ARCHITECT], "Enter")
    check(server, ARCHITECT, TEXT + ";", result)


def test_a_pane_that_is_not_scrolled_gets_the_same_text(server, tmp_path):
    env = dict(server.inside(PM), ARCHITECT_INBOX_DIR=str(tmp_path / "inbox"),
               TRUSTY_MPM_CONFIG_DIR=str(tmp_path / "cfg"))
    check(server, ARCHITECT, RELAY_TEXT,
          run(server, ["bash", os.path.join(SCRIPTS, "relay.sh"), ARCHITECT, RELAY_TEXT], env))
    assert not server.in_mode(ARCHITECT)
