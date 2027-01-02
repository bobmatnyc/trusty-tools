"""The node's side of one agent run: start it, end it, keep its work, remove it (#14589).

Why: the time limit, a stop and a lost connection must end the agent on the node, without the caller's machine.
What: `run DIR` makes the checkout, starts the agent in bwrap in its own systemd scope, and reads heartbeats and `stop`
on stdin. When the agent ends, or a limit, a stop, end of file or silence on stdin comes, it kills the whole scope and
writes `out/` (patch.diff, agent.log, and node.json last). A second process, the janitor, lives from the start: it does
the same if the supervisor dies, and removes the folder `keep_s` after the end if nobody fetched it. The other verbs
come over ssh: `fetch` prints one JSON line and then a tar of `out/`; `remove` kills what is left and deletes the
folder; `look` reports what is still there. A look that cannot see is an error, never "nothing".
The caller joins this file and `tree.py` into one program (`agent_run/direct.py`, `node_program`).
Test: `tests.test_supervisor`, `tests.test_hostile`, `tests.test_flow`.
"""

from __future__ import annotations

import contextlib
import fcntl
import hashlib
import json
import os
import re
import select
import shutil
import signal
import subprocess
import sys
import tarfile
import time
from pathlib import Path
from typing import IO, NoReturn, TypedDict

import tree

CGROUPS = Path(os.environ.get("AGENT_RUN_CGROUP_ROOT", "/sys/fs/cgroup"))      # the tests name a stand-in
NET_UNIX = Path(os.environ.get("AGENT_RUN_NET_UNIX", "/proc/net/unix"))
FOLDER = re.compile(r"/var/tmp/agent-run-r[0-9]{8}-[0-9]{6}-[0-9a-f]{8}")
LOG_LIMIT = 64 * 1024 * 1024
RECORD_LIMIT = 1024 * 1024    # node.json: 100 names and a detail, all of limited length
RESERVE = 1024 * 1024         # kept free inside the run folder, so that the end can always be written
KEEP_S = 86400.0              # when spec.json does not say it
KILL_WAIT_S = 20.0
SCOPE_WAIT_S = 15.0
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
    box_limit: int          # bytes that the agent's folder may take
    patch_limit: int
    disk_free: int          # the run ends when the node's disk has less than this


class CannotTell(Exception):
    """The node cannot be read, so nothing is proven."""


def unit_name(d: Path) -> str:
    return f"{d.name}.scope"


def unit_dirs(d: Path) -> list[Path]:
    """Every control group of the run's scope, children included."""
    if not (CGROUPS / "cgroup.controllers").is_file():
        raise CannotTell(f"{CGROUPS} is not a cgroup v2 tree")
    def failed(exc: OSError) -> None:
        if not isinstance(exc, FileNotFoundError):          # a group that ended while we looked is gone
            raise CannotTell(f"a control group cannot be read: {type(exc).__name__}") from exc
    name = unit_name(d)
    return [Path(p) for p, _, _ in os.walk(CGROUPS, onerror=failed) if name in Path(p).parts]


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


def set_up(d: Path) -> None:
    """The checkout, a repository in it for the agent, and one of our own in `git/` that the agent never sees."""
    for name in ("box/work", "box/home", "box/tmp", "etc"):
        (d / name).mkdir(parents=True)
    for name, text in ETC.items():
        (d / "etc" / name).write_text(text.format(uid=os.getuid(), gid=os.getgid()))
    work = d / "box/work"
    subprocess.run(["tar", "-xf", str(d / "base.tar"), "-C", str(work)], check=True, timeout=SETUP_WAIT_S)
    tree.make_base(d / "git", work)
    for args in (["init", "-q", "-b", "main"], ["add", "-A", "-f"],
                 ["-c", "user.name=agent-run", "-c", "user.email=agent-run@invalid", "-c", "commit.gpgsign=false",
                  "commit", "-q", "--allow-empty", "--no-verify", "-m", "base"]):
        subprocess.run(["git", *args], cwd=work, env=tree.git_env(), check=True, timeout=SETUP_WAIT_S,
                       stdin=subprocess.DEVNULL, capture_output=True)      # the pinned files only; no agent yet


def read_spec(d: Path) -> Spec:
    spec: Spec = json.loads((d / "spec.json").read_text())
    return spec


def read_budget(d: Path) -> tree.Budget | None:
    """The limits of the save; None when spec.json is missing, cut or without them, as after an upload that was cut."""
    try:
        spec = read_spec(d)
        limits = spec["patch_limit"], spec["disk_free"]
    except (OSError, ValueError, RecursionError, KeyError, TypeError):
        return None
    return tree.Budget(*limits) if all(type(n) is int and n >= 0 for n in limits) else None


def has_end(d: Path) -> bool:
    """`out/` is complete: a whole node.json, the log, and the patch that node.json names. A power cut can leave the
    names without the bytes; such an end is made again."""
    out = d / "out"
    try:
        with open(out / "node.json", "rb") as f:
            node = json.loads(f.read(RECORD_LIMIT))
        want = node["patch_sha256"]
        if type(node["killed"]) is not bool or not (out / "agent.log").is_file():
            return False
        if want is None:
            return True
        with open(out / "patch.diff", "rb") as f:
            digest = hashlib.sha256()
            while data := f.read(1 << 20):
                digest.update(data)
        return bool(digest.hexdigest() == want)
    except (OSError, ValueError, RecursionError, KeyError, TypeError):
        return False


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
    argv = [program("systemd-run"), "--user", "--scope", "--quiet", "--collect", f"--unit={unit_name(d)}",
            f"--description=agent-run {d.name}"]        # else systemd logs the command, task text included
    for name, value in limits.items():
        argv += ["-p", f"{name}={value}"]
    argv += ["/usr/bin/env", "-i", "PATH=/usr/bin:/bin", *sandbox(d, spec, program("bwrap"))]
    return subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT, cwd="/")


def release(d: Path, proc: subprocess.Popen[bytes]) -> None:
    """Let the agent begin only after its process was seen in the scope: `clean` rests on that scope later."""
    assert proc.stdin
    limit = time.monotonic() + SCOPE_WAIT_S
    while proc.pid not in unit_pids(d):
        if proc.poll() is not None or time.monotonic() >= limit:
            raise RuntimeError("the agent's scope was not seen, so the agent was not started")
        time.sleep(0.05)
    proc.stdin.write(b"go\n")
    proc.stdin.close()


class Meter:
    """How much the box takes, measured by `du` beside the run; a slow `du` runs less often."""

    def __init__(self, d: Path, spec: Spec) -> None:
        self.d, self.spec = d, spec
        self.proc: subprocess.Popen[bytes] | None = None
        self.begin = self.next = 0.0

    def over(self, now: float) -> bool:
        disk = os.statvfs(self.d)
        if disk.f_bavail * disk.f_frsize < self.spec["disk_free"]:
            return True
        if self.proc is None:
            if now >= self.next:
                self.begin = now
                self.proc = subprocess.Popen(["du", "-sk", str(self.d / "box")], stdin=subprocess.DEVNULL,
                                             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            return False
        if self.proc.poll() is None:
            return False
        words = self.proc.communicate()[0].split(maxsplit=1)
        self.proc, self.next = None, now + max(0.5, 5 * (now - self.begin))
        return bool(words) and int(words[0]) * 1024 > self.spec["box_limit"]

    def close(self) -> None:
        if self.proc:
            self.proc.kill()
            self.proc.communicate()

def say(event: str) -> None:
    try:
        print(json.dumps({"event": event}), flush=True)
    except OSError:
        pass                                    # the caller is gone; stdin tells us so


def watch(proc: subprocess.Popen[bytes], spec: Spec, log: Path, meter: Meter) -> str:
    """Wait for the first of: the agent's end, the time limit, a stop, a lost caller, too much data."""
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
        if meter.over(now):
            return "size_limit"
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
    out, notes = d / "out", [detail]
    saved: tree.Saved | None = None
    try:
        gone = kill_unit(d)
    except CannotTell as exc:
        gone = False
        notes.append(str(exc))
    budget = read_budget(d)
    try:
        if cut := cut_log(out / "agent.log", budget.disk_free if budget else 0) if gone else 0:
            notes.append(f"the log was cut: its first {cut} bytes are gone")
    except (OSError, RuntimeError) as exc:      # `send` still sends no more than its end
        notes.append(f"the log was not cut on the node: {exc}")
    if not gone:
        notes.append("the agent may still run, so its tree was not read")
    elif (d / "git").is_dir() and budget is None:
        notes.append("the patch was not saved: spec.json cannot be read")
    elif (d / "git").is_dir() and budget:
        try:
            saved = tree.save(d / "git", d / "box/work", out / "patch.diff", budget)
        except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
            notes.append(f"the patch was not saved: {exc}")
    node = {"reason": reason, "detail": " ".join(n for n in notes if n)[:2000], "exit_code": exit_code,
            "agent_s": agent_s, "killed": gone, "patch_sha256": saved and saved.sha256,
            "missing": saved.missing[:50] if saved else [], "missing_count": len(saved.missing) if saved else 0,
            "ignored": saved.ignored[:50] if saved else [], "ignored_count": len(saved.ignored) if saved else 0}
    (out / "reserve").unlink(missing_ok=True)
    for name in ("base.tar", "git", "box") if gone else ("base.tar",):
        try:
            write_end(out, node)
            return
        except OSError:                         # a full disk: free what is saved already or cannot be saved
            tree.remove(d / name)
    write_end(out, node)                        # if this fails too, a later `fetch` or the janitor ends the run


def cut_log(log: Path, disk_free: int) -> int:
    """Keep the end of a log that is over LOG_LIMIT, in place. Returns the bytes that went. A log with holes can take
    up to LOG_LIMIT more disk by this, so it is cut only when that much stays free."""
    log.touch()
    size = log.stat().st_size
    if size <= LOG_LIMIT:
        return 0
    if log.stat().st_blocks * 512 < size:
        tree.Budget(0, disk_free).check(log.parent, LOG_LIMIT)
    note = 100
    with open(log, "r+b") as f:
        f.seek(size - LOG_LIMIT + note)
        f.readline(1 << 20)                     # begin with a whole line
        read = gone = f.tell()
        write = note
        while True:
            f.seek(read)
            if not (data := f.read(1 << 20)):
                break
            f.seek(write)
            write += f.write(data)
            read += len(data)
        f.truncate(write)
        f.seek(0)
        f.write((b"[agent-run: the first %d bytes were cut]" % gone).ljust(note - 1) + b"\n")
    return gone


def write_end(out: Path, node: dict[str, object]) -> None:
    (out / "node.part").write_text(json.dumps(node))
    os.replace(out / "node.part", out / "node.json")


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
    try:
        spec = read_spec(d)
        keep_s = float(spec["keep_s"])
    except (OSError, ValueError, RecursionError, KeyError, TypeError):
        spec, keep_s = None, KEEP_S
    if os.fork() == 0:
        held.close()                            # the lock stays with the supervisor, and ends with it
        janitor(d, keep_s)
    if spec is None:
        finish(d, "setup_error", "spec.json cannot be read", None, None)
        say("done")
        return 0
    reason, detail, code, agent_s = "setup_error", "", None, None
    log, meter = d / "out/agent.log", Meter(d, spec)
    try:
        (d / "out/reserve").write_bytes(os.urandom(RESERVE))
        with open(log, "wb") as f:
            set_up(d)
            proc = start_agent(d, spec, f)
            try:
                release(d, proc)
                begin = time.monotonic()
                say("started")
                reason = watch(proc, spec, log, meter)
                agent_s = round(time.monotonic() - begin, 3)
            finally:
                meter.close()
                proc.kill()                     # before kill_unit: a scope that is still being made
                proc.wait()
            if reason == "exited":
                code = proc.returncode if proc.returncode >= 0 else 128 - proc.returncode
                if log.stat().st_size > LOG_LIMIT:
                    reason = "log_limit"        # it was too fast for `watch`
    except (OSError, RuntimeError, subprocess.SubprocessError, CannotTell) as exc:
        detail = str(exc)
    finish(d, reason, detail, code, agent_s)
    say("done")
    return 0


def salvage(d: Path) -> bool:
    """End and save a run whose supervisor is gone. False: a supervisor still has it."""
    if not (d / "lock").exists():
        (d / "base.tar").unlink(missing_ok=True)        # no supervisor ever began; an upload that filled the disk
    held = lock(d)
    if held is None:
        return False
    with held:
        if not has_end(d):
            (d / "out").mkdir(exist_ok=True)
            (d / "out/agent.log").touch()
            began = (d / "git").is_dir() or (d / "out/patch.diff").exists()
            reason = "unreachable" if began else "setup_error"
            finish(d, reason, "the supervisor on the node was gone", None, None)
    return True


def janitor(d: Path, keep_s: float) -> NoReturn:
    """Outlive the supervisor: save its run if it dies, and remove the folder `keep_s` after the end."""
    os.setsid()
    null = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        os.dup2(null, fd)
    ended: float | None = None
    try:
        while d.exists():
            time.sleep(0.3)
            if ended is None:
                try:
                    if has_end(d) or salvage(d):
                        ended = time.monotonic()
                except Exception:               # whatever it is, the folder must still go after keep_s
                    ended = time.monotonic()    # it cannot be saved now; `fetch` tries again until it is removed
            elif time.monotonic() - ended >= keep_s:
                with contextlib.suppress(CannotTell):
                    kill_unit(d)
                tree.delete(d)
                break
    finally:
        os._exit(0)


def fetch(d: Path) -> int:
    """`absent`, `running`, or `done` with the tar. A dead supervisor's run is ended and saved here."""
    state = "done"
    if not d.is_dir():
        state = "absent"
    elif not has_end(d) and not salvage(d):
        state = "running"
    print(json.dumps({"state": state}), flush=True)
    if state == "done":
        budget = read_budget(d)
        send(d / "out", budget.patch_limit if budget else 0)
    return 0


def send(out: Path, patch_limit: int) -> None:
    """The saved work as a tar on stdout. Each part has a limit, so the whole always fits what the caller takes
    (`OVERHEAD` in agent_run/settle.py), also when a file still grows. Of a longer file its end is sent."""
    with tarfile.open(fileobj=sys.stdout.buffer, mode="w|") as tar:
        for name, limit in (("patch.diff", patch_limit), ("agent.log", LOG_LIMIT), ("node.json", RECORD_LIMIT)):
            with contextlib.suppress(FileNotFoundError), open(out / name, "rb") as f:
                size = os.fstat(f.fileno()).st_size
                info = tarfile.TarInfo(name)
                info.size = min(size, limit)
                f.seek(size - info.size)
                tar.addfile(info, f)


def look(d: Path) -> int:
    """One JSON object: what of the run is still on the node. Any error ends without that object."""
    left: list[str] = []
    if tree.leftovers(d):
        left.append("folder")
    if unit_pids(d):
        left.append("agent processes")
    if str(d) in NET_UNIX.read_text(errors="replace"):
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
        return 0 if kill_unit(d) and tree.delete(d) else 1
    if verb == "look":
        return look(d)
    print(f"unknown verb {verb}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
