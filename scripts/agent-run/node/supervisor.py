"""The node's side of one agent run: start it, end it, keep its work, remove it (#14589).

Why: the time limit, a stop and a lost connection must end the agent on the node, without the caller's machine.
What: one stdlib file. `run DIR` is started from the run folder: it makes the checkout, starts the agent in bwrap in
its own systemd scope, and reads heartbeats and `stop` on stdin. When the agent ends, or the time limit, a stop, end
of file or silence on stdin comes, it kills the whole scope, writes `out/` (patch.diff, agent.log, and node.json last)
and leaves a waiting process that removes the folder after `keep_s` if nobody fetched it. The other verbs come over
ssh as `python3 -I - VERB DIR`: `fetch` prints one JSON line and then a tar of `out/`; `remove` kills what is left
and deletes the folder; `look` reports what is still there. A look that cannot see is an error, never "nothing".
Test: `tests.test_supervisor`, `tests.test_flow`.
"""

from __future__ import annotations

import fcntl
import hashlib
import json
import os
import re
import select
import shutil
import signal
import stat
import subprocess
import sys
import time
from pathlib import Path
from typing import IO, NoReturn, TypedDict

CGROUPS = Path(os.environ.get("AGENT_RUN_CGROUP_ROOT", "/sys/fs/cgroup"))      # the tests name a stand-in
NET_UNIX = Path(os.environ.get("AGENT_RUN_NET_UNIX", "/proc/net/unix"))
FOLDER = re.compile(r"/var/tmp/agent-run-r[0-9]{8}-[0-9]{6}-[0-9a-f]{8}")
OUT_FILES = ("patch.diff", "agent.log", "node.json")
LOG_LIMIT = 64 * 1024 * 1024
KILL_WAIT_S = 20.0
SETUP_WAIT_S = 300.0
ETC = {
    "passwd": "agent:x:{uid}:{gid}:agent:/box/home:/bin/bash\n",
    "group": "agent:x:{gid}:\n",
    "hosts": "127.0.0.1 localhost\n",
    "nsswitch.conf": "passwd: files\ngroup: files\nhosts: files\n",
    "resolv.conf": "# no name server\n",
}


class Spec(TypedDict):
    """`spec.json`, written by the caller."""

    command: list[str]          # as the sandbox sees it
    env: dict[str, str]
    url_variable: str
    agent_exe: str              # path on the node; "" = the uploaded file `agent`
    wall_s: float
    silence_s: float
    keep_s: float
    cpus: float
    mem: str


class CannotTell(Exception):
    """The node cannot be read, so nothing is proven."""


def unit_name(d: Path) -> str:
    return f"{d.name}.scope"


def unit_dirs(d: Path) -> list[Path]:
    """Every control group of the run's scope, children included."""
    if not (CGROUPS / "cgroup.controllers").is_file():
        raise CannotTell(f"{CGROUPS} is not a cgroup v2 tree")
    name = unit_name(d)
    return [Path(p) for p, _, _ in os.walk(CGROUPS) if name in Path(p).parts]


def unit_pids(d: Path) -> list[int]:
    pids: list[int] = []
    for group in unit_dirs(d):
        try:
            pids += [int(x) for x in (group / "cgroup.procs").read_text().split()]
        except (FileNotFoundError, OSError) as exc:
            if group.exists():
                raise CannotTell(f"a control group cannot be read: {type(exc).__name__}") from exc
    return pids


def kill_unit(d: Path) -> bool:
    """Kill all of the scope until it is seen empty twice. A new session does not leave a scope."""
    limit, quiet = time.monotonic() + KILL_WAIT_S, 0
    while time.monotonic() < limit:
        pids = unit_pids(d)
        quiet = 0 if pids else quiet + 1
        if quiet == 2:
            return True
        for pid in pids:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        time.sleep(0.1)
    return False


def open_up(top: Path) -> None:
    """Make a tree readable and removable again; links are not followed."""
    for path, dirs, files in os.walk(top, topdown=True):
        for name in dirs + files:
            p = os.path.join(path, name)
            mode = os.lstat(p).st_mode
            if stat.S_ISDIR(mode):
                os.chmod(p, stat.S_IMODE(mode) | 0o700)
            elif stat.S_ISREG(mode) and not mode & 0o400:
                os.chmod(p, stat.S_IMODE(mode) | 0o600)


def git(*args: str, out: IO[bytes] | int = subprocess.DEVNULL) -> None:
    """git with no setting but its own; stderr ends in the exception's text."""
    env = {"PATH": os.environ["PATH"], "HOME": "/nonexistent", "GIT_CONFIG_GLOBAL": "/dev/null",
           "GIT_CONFIG_NOSYSTEM": "1", "GIT_ATTR_NOSYSTEM": "1", "LC_ALL": "C"}
    done = subprocess.run(["git", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", *args], env=env,
                          stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.PIPE, timeout=SETUP_WAIT_S)
    if done.returncode:
        raise RuntimeError(f"git failed: {done.stderr.decode(errors='replace').strip()[-300:]}")


def set_up(d: Path) -> None:
    """The checkout with one base commit; `git/` is a copy of its repository that the agent never sees."""
    for name in ("box/work", "box/home", "box/tmp", "etc"):
        (d / name).mkdir(parents=True)
    for name, text in ETC.items():
        (d / "etc" / name).write_text(text.format(uid=os.getuid(), gid=os.getgid()))
    work = str(d / "box/work")
    subprocess.run(["tar", "-xf", str(d / "base.tar"), "-C", work], check=True, timeout=SETUP_WAIT_S)
    git("init", "-q", "-b", "main", work)
    git("-C", work, "add", "-A", "-f")
    git("-C", work, "-c", "user.name=agent-run", "-c", "user.email=agent-run@invalid", "-c", "commit.gpgsign=false",
        "commit", "-q", "--allow-empty", "--no-verify", "-m", "base")
    shutil.copytree(d / "box/work/.git", d / "git", symlinks=True)


def save_patch(d: Path) -> None:
    """The tree against the base commit, untracked files too, with our own repository and settings."""
    if (d / "box/work").is_symlink() or not (d / "box/work").is_dir():
        raise RuntimeError("the agent replaced its work folder by a link or removed it")
    open_up(d / "box/work")
    ours = ("--git-dir", str(d / "git"), "--work-tree", str(d / "box/work"))
    git(*ours, "add", "-A")
    with open(d / "out/patch.part", "wb") as f:
        git(*ours, "diff", "--cached", "--binary", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all",
            "HEAD", out=f)
    os.replace(d / "out/patch.part", d / "out/patch.diff")


def sandbox(d: Path, spec: Spec, bwrap: str) -> list[str]:
    """The whole bwrap command: no network, a cleared environment, the box and the socket folder only."""
    words = [bwrap, "--unshare-all", "--die-with-parent", "--new-session", "--clearenv", "--hostname", "agent",
             "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib",
             "--symlink", "usr/lib64", "/lib64", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
             "--bind", str(d / "box"), "/box"]
    for name in ETC:
        words += ["--ro-bind", str(d / "etc" / name), f"/etc/{name}"]
    words += ["--ro-bind", spec["agent_exe"] or str(d / "agent"), "/opt/bin/agent",
              "--ro-bind", str(d / "bridge.py"), "/opt/bridge.py", "--ro-bind", str(d / "sock"), "/opt/sock"]
    env = {"HOME": "/box/home", "PATH": "/usr/bin:/opt/bin", "TMPDIR": "/box/tmp", "LANG": "C.UTF-8", **spec["env"]}
    for name, value in env.items():
        words += ["--setenv", name, value]
    return [*words, "--chdir", "/box/work", "--", "/usr/bin/python3", "-I", "-B", "/opt/bridge.py", "/opt/sock/s",
            spec["url_variable"], *spec["command"]]


def program(name: str) -> str:
    path = shutil.which(name)
    if not path:
        raise RuntimeError(f"{name} is not on the node")
    return path


def start_agent(d: Path, spec: Spec, log: IO[bytes]) -> subprocess.Popen[bytes]:
    """bwrap in its own scope. systemd ends the scope by itself if this process is gone (RuntimeMaxSec)."""
    limits = {"MemoryMax": spec["mem"], "MemorySwapMax": "0", "CPUQuota": f"{spec['cpus'] * 100:g}%",
              "TasksMax": "2048", "RuntimeMaxSec": f"{spec['wall_s'] + 60:g}"}
    argv = [program("systemd-run"), "--user", "--scope", "--quiet", "--collect", f"--unit={unit_name(d)}"]
    for name, value in limits.items():
        argv += ["-p", f"{name}={value}"]
    argv += ["/usr/bin/env", "-i", "PATH=/usr/bin:/bin", *sandbox(d, spec, program("bwrap"))]
    return subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, cwd="/")


def say(event: str) -> None:
    try:
        print(json.dumps({"event": event}), flush=True)
    except OSError:
        pass                                    # the caller is gone; stdin tells us so


def watch(proc: subprocess.Popen[bytes], spec: Spec, log: Path) -> str:
    """Wait for the first of: the agent's end, the time limit, a stop, a lost caller, a log that is too long."""
    end = time.monotonic() + spec["wall_s"]
    heard = time.monotonic()
    while proc.poll() is None:
        now = time.monotonic()
        if now >= end:
            return "timeout"
        if now - heard >= spec["silence_s"]:
            return "unreachable"
        if log.stat().st_size > LOG_LIMIT:
            return "log_limit"
        if select.select([0], [], [], 0.1)[0]:
            data = os.read(0, 4096)
            if not data:
                return "unreachable"
            if b"stop" in data:
                return "cancelled"
            heard = now
    return "exited"


def finish(d: Path, reason: str, detail: str, exit_code: int | None, agent_s: float | None) -> None:
    """Kill first, then save, then say so: node.json is written last and names the hash of the patch."""
    try:
        gone = kill_unit(d)
    except CannotTell as exc:
        gone, detail = False, f"{detail} {exc}".strip()
    patch: str | None = None
    if not gone:
        detail = f"{detail} the agent may still run, so its tree was not read".strip()
    elif (d / "git").is_dir():
        try:
            save_patch(d)
            patch = hashlib.sha256((d / "out/patch.diff").read_bytes()).hexdigest()
        except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
            detail = f"{detail} the patch was not saved: {exc}".strip()
    node = {"reason": reason, "detail": detail, "exit_code": exit_code, "agent_s": agent_s, "killed": gone,
            "patch_sha256": patch}
    (d / "out/node.part").write_text(json.dumps(node))
    os.replace(d / "out/node.part", d / "out/node.json")


def lock(d: Path) -> IO[str] | None:
    """The supervisor's lock; None while another process has it."""
    f = open(d / "lock", "a", encoding="ascii")
    try:
        fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        f.close()
        return None
    return f


def run(d: Path) -> int:
    os.chdir("/")
    signal.signal(signal.SIGHUP, signal.SIG_IGN)
    held = lock(d)
    if held is None or (d / "out").exists():
        return 1                                # another process has settled this run already
    (d / "out").mkdir()
    spec: Spec = json.loads((d / "spec.json").read_text())
    reason, detail, code, agent_s = "setup_error", "", None, None
    log = d / "out/agent.log"
    try:
        with open(log, "wb") as f:
            set_up(d)
            begin = time.monotonic()
            proc = start_agent(d, spec, f)
            try:
                say("started")
                reason = watch(proc, spec, log)
                agent_s = round(time.monotonic() - begin, 3)
            finally:
                proc.kill()                     # before kill_unit: a scope that is still being made
                proc.wait()
            if reason == "exited":
                code = proc.returncode if proc.returncode >= 0 else 128 - proc.returncode
    except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
        detail = str(exc)
    finish(d, reason, detail, code, agent_s)
    say("done")
    if os.fork() == 0:
        wait_for_fetch(d, spec["keep_s"])
    return 0


def wait_for_fetch(d: Path, keep_s: float) -> NoReturn:
    """Keep the saved work for `keep_s`, then remove it; end at once when the folder is gone."""
    os.setsid()
    null = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        os.dup2(null, fd)
    limit = time.monotonic() + keep_s
    while d.exists() and time.monotonic() < limit:
        time.sleep(0.3)
    delete(d)
    os._exit(0)


def delete(d: Path) -> None:
    if d.is_dir() and not d.is_symlink():
        d.chmod(0o700)
        open_up(d)
        shutil.rmtree(d, ignore_errors=True)


def fetch(d: Path) -> int:
    """`absent`, `running`, or `done` with the tar. A dead supervisor's run is ended and saved here."""
    state = "done"
    if not d.is_dir():
        state = "absent"
    elif not (d / "out/node.json").is_file():
        held = lock(d)
        if held is None:
            state = "running"
        elif not (d / "out/node.json").is_file():
            (d / "out").mkdir(exist_ok=True)
            (d / "out/agent.log").touch()
            reason = "unreachable" if (d / "git").is_dir() else "setup_error"
            finish(d, reason, "the supervisor on the node was gone", None, None)
    print(json.dumps({"state": state}), flush=True)
    if state == "done":
        names = [n for n in OUT_FILES if (d / "out" / n).is_file()]
        return subprocess.run(["tar", "-cf", "-", "-C", str(d / "out"), *names], check=False).returncode
    return 0


def look(d: Path) -> int:
    """One JSON object: what of the run is still on the node. Any error ends without that object."""
    left: list[str] = []
    if os.path.lexists(d):
        left.append("folder")
    if unit_pids(d):
        left.append("agent processes")
    if str(d) in NET_UNIX.read_text():
        left.append("tunnel socket")
    table = subprocess.run(["ps", "-A", "-ww", "-o", "pid=", "-o", "ppid=", "-o", "args="], check=True, text=True,
                           capture_output=True, errors="replace").stdout
    rows = {int(r[0]): (int(r[1]), r[2]) for r in (x.split(None, 2) for x in table.splitlines()) if len(r) == 3}
    pid = os.getpid()
    if pid not in rows:
        raise CannotTell("the process list does not hold this process")
    while pid in rows:                          # this look and the shells above it name the folder themselves
        pid = rows.pop(pid)[0]
    if any(str(d) in args for _, args in rows.values()):
        left.append("process")
    print(json.dumps({"left": left}))
    return 0


def main(argv: list[str]) -> int:
    verb, d = argv[0], Path(argv[1])
    if not FOLDER.fullmatch(str(d)):
        print("not a run folder", file=sys.stderr)
        return 2
    if verb == "run":
        return run(d)
    if verb == "fetch":
        return fetch(d)
    if verb == "remove":
        gone = kill_unit(d)
        delete(d)
        return 0 if gone else 1
    if verb == "look":
        return look(d)
    print(f"unknown verb {verb}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
