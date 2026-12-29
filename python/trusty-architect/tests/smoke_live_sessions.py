#!/usr/bin/env python3
"""smoke_live_sessions.py: #14005 end to end on Linux: real tmux servers, the real dashboard server, plain HTTP.

Isolation: everything lives in one new temporary folder. It holds a private HOME, a private TMUX_TMPDIR with two tmux servers of this
script's own (the default name and `-L tm-ws-<own name>`), a copy of scripts/, schemas/ and templates/ as the Architect directory, made-up
ledgers, and the dashboard on a free port of 127.0.0.1. The environment is built from nothing, so no setting of the caller reaches a child,
and `tm` and `tailscale` are stubs that fail. It never contacts the machine's own tmux servers, sessions, tm daemon or dashboard.
The dashboard and the daily check run with LC_ALL=C, as under a service manager that sets no UTF-8 locale: tmux then prints `_` for every
tab unless it is asked with -u.
Cleanup, also after a failure, Ctrl-C, SIGTERM or SIGHUP: it ends the one dashboard process it started, runs kill-server on the two socket
paths inside its own folder, then removes the folder. A tmux server that could not be ended makes the run fail.
What: every live agent session of both servers is counted and a plain shell is not; the goals of GET /api/il are the ledger's, also after
a change; the daily check reads never, ok, then failed after a ledger is cut off; no ledger file is written; the page carries the parts
that show all this. It needs tmux and Python 3.12 or later, no node and no browser.
Usage: python3 tests/smoke_live_sessions.py      (exit 0: every step passed; 1: a step or the cleanup failed; 2: tmux is missing)
pytest does not collect this file; tests/test_dashboard_goal_ledger.py runs the page's own functions.
"""
import hashlib
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

SUB = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WS = "tm-ws-smoke"
WAIT_S = 20


class Failed(Exception):
    pass


def step(what, got, want):
    if got != want:
        raise Failed(f"{what}\n  got:  {got!r}\n  want: {want!r}")
    print(f"ok   {what}", flush=True)


def write(path, value):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(value if isinstance(value, str) else json.dumps(value))
    return path


def ledger(code, *goals):
    return {"schema": 1, "code": code, "v": 1, "config": {}, "items": [], "tasks": [], "next": {},
            "goals": [{"id": f"{code}-G{n:02x}", "rank": rank, "title": title, "finish": "it is out", "status": status, "maps": ""}
                      for n, rank, title, status in goals]}


class Smoke:
    def __init__(self, tmp):
        self.t, self.server = tmp, None
        self.arch, self.home, self.tmux_dir, self.bin = (os.path.join(tmp, d) for d in ("architect", "home", "tmux", "bin"))
        for d in (self.home, self.tmux_dir, self.bin):
            os.makedirs(d, mode=0o700)
        self.env = {"HOME": self.home, "TMUX_TMPDIR": self.tmux_dir, "TMPDIR": tmp, "PATH": self.bin + os.pathsep + os.environ.get("PATH", os.defpath),
                    "LC_ALL": "C.UTF-8", "TERM": "xterm", "SHELL": "/bin/sh", "XDG_DATA_HOME": os.path.join(self.home, "data"), "XDG_RUNTIME_DIR": self.home,
                    "TRUSTY_DATA_DIR_OVERRIDE": os.path.join(self.home, "data"), "TM_HEALTH": "off", "PYTHONDONTWRITEBYTECODE": "1"}
        self.no_locale = dict(self.env, LC_ALL="C")   # for the code under test; the script's own tmux calls keep UTF-8
        os.symlink(sys.executable, os.path.join(self.bin, "claude"))   # a program whose process is called claude
        for name in ("tm", "tailscale"):
            os.chmod(write(os.path.join(self.bin, name), "#!/bin/sh\nexit 1\n"), 0o755)

    def socket(self, name):
        return os.path.join(self.tmux_dir, f"tmux-{os.getuid()}", name)

    def tmux(self, name, *args):
        """tmux on the server `name` inside this script's folder, by socket path: it can reach no other server."""
        os.makedirs(os.path.dirname(self.socket(name)), mode=0o700, exist_ok=True)
        r = subprocess.run(["tmux", "-S", self.socket(name), "-f", "/dev/null", *args], env=self.env, capture_output=True, text=True, timeout=20)
        if r.returncode:
            raise Failed(f"tmux {args[0]} on {name}: {r.stderr.strip()}")
        return r.stdout

    def session(self, server, name, project, agent=True):
        cwd = os.path.join(self.t, project)
        os.makedirs(cwd, exist_ok=True)
        run = [os.path.join(self.bin, "claude"), "-I", "-c", "import time; time.sleep(3600)"] if agent else ["/bin/sh"]
        self.tmux(server, "new-session", "-d", "-s", name, "-c", cwd, *run)

    def ledger_file(self, project, session):
        return os.path.join(self.t, project, ".trusty-mpm", "dbatg", session, "state.json")

    def get(self, path):
        with urllib.request.urlopen(f"http://127.0.0.1:{self.port}{path}", timeout=30) as r:
            return r.read().decode("utf-8")

    def api(self, path):
        return json.loads(self.get(path))

    def build(self):
        for d in ("scripts", "schemas", "templates"):
            shutil.copytree(os.path.join(SUB, d), os.path.join(self.arch, d), ignore=shutil.ignore_patterns("__pycache__"))
        os.makedirs(os.path.join(self.arch, "inbox"))
        write(os.path.join(self.arch, "local", "projects", "roots.json"), {p: os.path.join(self.t, p) for p in ("alpha", "beta")})
        self.goals = os.path.join(self.arch, "local", "il", ".trusty-mpm", "dbatg", "tm-architect", "state.json")
        write(self.goals, ledger("ab", (5, 2, "ledger title", "active"), (6, 1, "finished", "done")))
        self.ledgers = [write(self.ledger_file(p, s), ledger(c, (5, 1, "own goal", "active")))
                        for p, s, c in (("alpha", "tm-one", "aa"), ("alpha", "review", "ab"), ("beta", "tm-two", "ba"))]
        write(os.path.join(self.arch, "local", "owner-queue", "goals", "G05.json"),   # an old dashboard record
              {"version": 1, "kind": "directed", "rank": 7, "title": "old title", "lifecycle": "done", "sessions": ["tm-one"], "updated": "2026-01-01T00:00:00Z"})
        self.session("default", "tm-one", "alpha")
        self.session("default", "review", "alpha")
        self.session("default", "scratch", "alpha", agent=False)
        self.session(WS, "tm-two", "beta")
        want = {"default": {"tm-one": "claude", "review": "claude", "scratch": "sh"}, WS: {"tm-two": "claude"}}
        end = time.monotonic() + WAIT_S
        while True:   # a new pane shows its program only once the program has started
            seen = {s: dict(line.split(" ", 1) for line in self.tmux(s, "list-panes", "-a", "-F", "#{session_name} #{pane_current_command}").splitlines()) for s in want}
            if seen == want or time.monotonic() > end:
                break
            time.sleep(0.2)
        step("tmux shows the four made-up sessions and what runs in them", seen, want)

    def serve(self):
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.port = s.getsockname()[1]
        with open(os.path.join(self.t, "server.log"), "w") as log:
            self.server = subprocess.Popen([sys.executable, os.path.join(self.arch, "scripts", "dashboard-serve.py"), "--port", str(self.port)],
                                           env=self.no_locale, cwd=self.arch, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
        end = time.monotonic() + WAIT_S
        while True:
            try:
                self.get("/config.json")
                return
            except OSError as e:
                if self.server.poll() is not None or time.monotonic() > end:
                    with open(os.path.join(self.t, "server.log")) as log:
                        raise Failed(f"the dashboard does not answer ({e}):\n{log.read()[-3000:]}") from e
                time.sleep(0.2)

    def daily_check(self):
        """One run of the poller's daily check, as fleet-poll.py calls it, without the rest of the poller."""
        result = os.path.join(self.arch, "local", "il-check.json")
        if os.path.exists(result):
            os.unlink(result)   # so a second run on the same day is due
        r = subprocess.run([sys.executable, "-c", "import sys, il_check; il_check.step(sys.argv[1], log=print)", self.arch], env=self.no_locale,
                           cwd=os.path.join(self.arch, "scripts"), capture_output=True, text=True, timeout=60)
        if r.returncode or not os.path.exists(result):
            raise Failed(f"the daily check saved no result: {r.stdout}{r.stderr}")
        return self.api("/api/il")["daily_check"]

    def shown_goals(self):
        row = next(r for r in self.api("/api/il")["sessions"] if r["main"])
        return [(g["id"], g["rank"], g["title"], g["status"]) for g in row["goals"]]

    def hashes(self):
        out = []
        for p in (self.goals, *self.ledgers):
            with open(p, "rb") as f:
                out.append(hashlib.sha256(f.read()).hexdigest())
        return out

    def run(self):
        self.build()
        before = self.hashes()
        self.serve()
        names = ["review", "tm-one", "tm-two"]
        fleet = self.api("/api/fleet")
        step("GET /api/fleet counts every live agent session, not the shell", (sorted(fleet["sessions"]), fleet["count"]), (names, 3))
        snap = self.api("/api/harness")
        step("GET /api/harness lists the same sessions", (sorted(s["name"] for s in snap["sessions"]), snap["sources"]["fleet"]), (names, "ok"))
        step("GET /api/projects says every tmux server was read", self.api("/api/projects")["sources"]["fleet"], "ok")
        step("GET /api/il lists every ledger", sorted(r["session"] for r in self.api("/api/il")["sessions"]), sorted([*names, "tm-architect"]))
        step("the goals are the ledger's, not the old record's", self.shown_goals(), [("ab-G06", 1, "finished", "done"), ("ab-G05", 2, "ledger title", "active")])
        step("the daily check has never run", self.api("/api/il")["daily_check"]["status"], "never")
        check = self.daily_check()
        step("the daily check is ok", (check["status"], check["findings"], check["pending"], check["sessions"]), ("ok", [], [], 3))
        step("no ledger was written", self.hashes(), before)
        write(self.goals, ledger("ab", (5, 1, "ledger title", "active"), (6, 2, "finished", "done")))
        step("a rank changed in the ledger is served at once", self.shown_goals(), [("ab-G05", 1, "ledger title", "active"), ("ab-G06", 2, "finished", "done")])
        write(self.ledger_file("beta", "tm-two"), '{"schema": 1, "goa')
        check = self.daily_check()
        step("a cut-off ledger fails the daily check", (check["status"], [(f["check"], f["session"]) for f in check["findings"]]), ("failed", [("ledgers", "tm-two")]))
        text = self.get("/")
        for part in ('id="goals-ledger"', 'id="goals-check"', 'id="il-check"', 'id="list-gn"', "BEGIN goalLedger", "BEGIN dailyCheck", "A tmux server could not be read"):
            step(f"the page has {part}", part in text, True)

    def close(self):
        """End what was started; False when a tmux server could not be ended. A server that is already gone is no failure."""
        ended = True
        if self.server and self.server.poll() is None:
            self.server.terminate()
            try:
                self.server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.server.kill()
                self.server.wait(timeout=10)
        for name in ("default", WS):
            if os.path.exists(self.socket(name)):
                try:
                    self.tmux(name, "kill-server")
                except (Failed, OSError, subprocess.SubprocessError) as e:
                    if not (isinstance(e, Failed) and any(gone in str(e) for gone in ("no server running", "No such file or directory"))):
                        print(f"cleanup: {name}: {e}", file=sys.stderr)
                        ended = False
        return ended


def main():
    if not shutil.which("tmux"):
        print("smoke: tmux is not on PATH", file=sys.stderr)
        return 2

    def stop(signum, frame):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, stop)
    if signal.getsignal(signal.SIGHUP) != signal.SIG_IGN:   # under nohup it stays ignored
        signal.signal(signal.SIGHUP, stop)
    tmp = os.path.realpath(tempfile.mkdtemp(prefix="tm-smoke-", dir="/tmp"))   # short: a unix socket path has room for about 100 bytes
    smoke, code = None, 1
    try:
        smoke = Smoke(tmp)
        smoke.run()
        code = 0
    except KeyboardInterrupt:
        print("FAIL interrupted", file=sys.stderr)
    except Exception as e:   # any error is a failed smoke run, and cleanup still follows
        print(f"FAIL {type(e).__name__}: {e}", file=sys.stderr)
    finally:
        for s in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            signal.signal(s, signal.SIG_IGN)   # a second signal must not cut the cleanup short
        try:
            if smoke and not smoke.close():
                code = 1
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
    print("smoke: passed" if code == 0 else "smoke: FAILED")
    return code


if __name__ == "__main__":
    sys.exit(main())
