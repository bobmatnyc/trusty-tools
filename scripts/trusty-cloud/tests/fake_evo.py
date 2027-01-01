"""A stand-in for `ssh` to a node that really holds things: containers, the run directory, the tunnel (#14192).

Why: a stop must leave nothing behind whatever moment it comes at, so the fake must be able to leave something.
What: `$FAKE_NODE` is a directory. `state.json` lists the containers (with the pid of their process) and the node
directories; `pids` gets a line (pid, time) per process, `steps` a line per command. A `docker run` lives until its process
ends or `rm -f` kills it; killing the ssh alone does not end it, as on a real node. `hold` ("before <text>" or
"after <text>") blocks the first command that holds the text there, after making `held`, until `go` exists. With `late`, the coding
container first shows up after the next listing. With `stuck`, `rm -f` removes nothing and
exits 1. `patch` holds the coder's change; with `cut`, half of the answer that carries it is lost, though the command
exits 0. With `flood`, that answer goes on for 400 MB, and `flooded` says how many bytes of it were taken. `volume` is a volume with the run's label. A command
that holds the text in `fail` does nothing and exits 255. Each line of `slow`
("<seconds> <text>") delays the commands that hold its text; the first line that fits counts. A name in use is refused with exit 125, as by docker. `gone` gets a line (time, name)
per container at the moment `rm -f` has killed it: the node's own word for when it ended. `argv` gets every whole command
line. The script that delivers a template's instructions runs as it is, with `home` as its home (#14197); with `lossy`, the
last byte of what it was sent is lost, though it exits 0. `node` holds the run folder's real files (#14692): the tunnel's
own text runs over them, as it is, when the tunnel's stdin or its ssh ends, and the forwarder leaves when the socket file is
gone. With `keeps`, the tunnel's ssh notices nothing and its text never runs: a node that hangs.
Test: used by `tests.test_stop_paths`.
"""
# #14192: a fake node with state.

import contextlib
import fcntl
import hashlib
import json
import os
import re
import shlex
import signal
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(os.environ["FAKE_NODE"])
FORWARDER = """import os, sys, time
print('{"event": "start", "port": 1}', flush=True)
end = time.monotonic() + 600
while os.path.exists(sys.argv[1]) and time.monotonic() < end:
    time.sleep(0.1)
sys.exit(4)"""
HOME, FILES = "/home/agent", ROOT / "node"
# `ps` must show an ssh, as for a real one. It gives its stdin to the node (fd 9) and stays until the text there has ended.
SSH = 'open(my $n, ">&=", 9); while (sysread(STDIN, my $b, 4096)) { syswrite($n, $b) } close $n; wait; exit($? >> 8)'

# In place of the driver's own script, which needs a repository; what the driver puts around it runs as it is (#14479).
TEST_STEP = 'cat > /dev/null; sh -c "$TC_TEST" < /dev/null; echo "TC_TEST_EXIT=$?"'


@contextlib.contextmanager
def node():
    with open(ROOT / "lock", "a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        path = ROOT / "state.json"
        state = json.loads(path.read_text()) if path.exists() else {"containers": {}, "late": {}, "dirs": []}
        yield state
        (ROOT / "state.new").write_text(json.dumps(state))
        os.replace(ROOT / "state.new", path)


def note_pid(pid):
    with open(ROOT / "pids", "a") as pids:
        pids.write(f"{pid} {time.time()}\n")


def hold(text, side):
    want = (ROOT / "hold").read_text().split(" ", 1) if (ROOT / "hold").exists() else ["", ""]
    if want[0] == side and want[1] in text and not (ROOT / "held").exists():
        (ROOT / "held").touch()
        while not (ROOT / "go").exists():
            time.sleep(0.02)


def run_container(words):
    name = words[words.index("--name") + 1]
    forwarder = name.endswith("-fwd")
    test = name.endswith("-test")
    argv = [sys.executable, "-c", FORWARDER, str(on_disk(f"tc-runs/{name[3:-4]}/signer.sock"))] if forwarder \
        else [sys.executable, __file__, "test-container", *(TEST_STEP if "TC_TESTED_TREE" in w else w for w in words[words.index("sh"):])] if test \
        else json.loads(os.environ["FAKE_NODE_SERVE"])
    # Docker's daemon knows a container before it runs: no command sees a running one that is not listed (the lock),
    # and a SIGTERM to this ssh waits until it is.
    ended = []
    signal.signal(signal.SIGTERM, lambda *_: ended.append(1))
    with node() as state:
        if name in {**state["containers"], **state["late"]}:        # #14626
            print(f'docker: Error response from daemon: Conflict. The container name "/{name}" is already in use', file=sys.stderr)
            return 125
        # The test step's output comes through this process, so that killing this ssh ends its output, as a real ssh.
        child = subprocess.Popen(argv, start_new_session=True, stdout=subprocess.PIPE if test else None,
                                 stderr=subprocess.DEVNULL if test else None)
        note_pid(child.pid)
        state["late" if (ROOT / "late").exists() and not forwarder else "containers"][name] = child.pid
    signal.signal(signal.SIGTERM, signal.SIG_DFL)
    if ended:
        os.kill(os.getpid(), signal.SIGTERM)
    if child.stdout:
        print(child.stdout.read().decode(), end="", flush=True)
    code = child.wait()
    with node() as state:
        if state["containers"].get(name) == child.pid:      # not a later one with the same name
            del state["containers"][name]
    return code


def flood():
    sent = 0
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)
    while sent < 400_000_000:
        sent += os.write(1, b"+a very large change\n" * 3000)
        (ROOT / "flooded.new").write_text(str(sent))
        os.replace(ROOT / "flooded.new", ROOT / "flooded")


def send_patch():
    if (ROOT / "flood").exists():
        return flood()
    patch = (ROOT / "patch").read_bytes() if (ROOT / "patch").exists() else b"diff\n"
    blob = hashlib.sha1(b"blob %d\0" % len(patch) + patch).hexdigest()
    answer = patch + f"\nTC_PATCH {'1' * 40} {blob}\n".encode()
    sys.stdout.buffer.write(answer[:len(answer) // 2] if (ROOT / "cut").exists() else answer)
    sys.stdout.flush()


def end_session(first, but=0):
    """A container ends as a whole, whatever process group its processes are in: here they share a session."""
    for pid in map(int, subprocess.run(["ps", "-axo", "pid="], capture_output=True, text=True).stdout.split()):
        with contextlib.suppress(ProcessLookupError, PermissionError):      # macOS: EPERM for a zombie's
            if pid != but and os.getsid(pid) == first:
                os.kill(pid, signal.SIGKILL)


def test_container(argv):
    """#14479: the end of a container's first process ends every process in it (Linux, pid_namespaces(7)), ssh or not."""
    code = subprocess.run(argv).returncode
    end_session(os.getpid(), but=os.getpid())
    return code


def docker(words):
    if words[0] == "run":
        return run_container(words)
    if words[0] == "exec" and ".claude/CLAUDE.md" in words[-1]:
        (ROOT / "home").mkdir(exist_ok=True)
        data = sys.stdin.buffer.read()
        return subprocess.run(words[words.index("sh"):], input=data[:-1] if (ROOT / "lossy").exists() else data,
                              env={"PATH": os.environ["PATH"], "HOME": str(ROOT / "home")}).returncode
    if words[0] == "exec":
        sys.stdin.buffer.read()
        print("0" * 40) if "TC_PATCH" not in words[-1] else send_patch()
    with node() as state:
        if words[:2] == ["rm", "-f"] and not (ROOT / "stuck").exists():
            for name in words[2:]:
                pid = state["containers"].pop(name, None)
                if pid:
                    end_session(pid)
                    with open(ROOT / "gone", "a") as gone:
                        gone.write(f"{time.time()} {name}\n")
        if words[0] == "rm" and (ROOT / "stuck").exists():
            print("Error response from daemon: cannot remove", file=sys.stderr)
            return 1
        if words[:2] == ["volume", "ls"] and (ROOT / "volume").exists():
            print("volume v1")
        if words[:2] == ["volume", "rm"]:
            if (ROOT / "stuck").exists():
                return 1
            (ROOT / "volume").unlink()
        if words[0] == "ps":
            for name in state["containers"]:
                print(f"container {name}")
            state["containers"].update(state["late"])
            state["late"] = {}
    return 0


def on_disk(path):
    """Where a path of the node user is in `node`; one without `/` starts at the home folder."""
    return FILES / os.path.relpath(os.path.join(HOME, path), HOME)


def tunnel(argv):
    """The ssh with `-R`: sshd binds the socket and runs the text, which outlives this ssh as on a real node (#14692)."""
    on_disk(argv[argv.index("-R") + 1].split(":")[0]).touch()
    if (ROOT / "keeps").exists() or "-N" in argv:
        os.execv("/usr/bin/perl", ["ssh", "-e", "sleep 600", "--", *argv])
    text = subprocess.Popen([sys.executable, __file__, "tunnel-text", argv[-1]], stdin=subprocess.PIPE, start_new_session=True)
    note_pid(text.pid)
    os.dup2(text.stdin.fileno(), 9)
    os.execv("/usr/bin/perl", ["ssh", "-e", SSH, "--", *argv])


def tunnel_text(text):
    code = subprocess.run(["sh", "-c", text.replace(HOME, str(FILES))]).returncode
    with node() as state:
        state["dirs"] = [d for d in state["dirs"] if on_disk(d).exists()]
    return code


def remote(text):
    if text == 'printf %s "$HOME"':
        print("/home/agent", end="")
        return 0
    if "ls -A" in text:
        with node() as state:
            print("".join(f"{Path(d).name}\n" for d in state["dirs"]), end="")
        return 0
    if text.startswith("cat > "):
        on_disk(shlex.split(text)[-1]).write_bytes(sys.stdin.buffer.read())
        return 0
    if text.startswith("for i in "):            # the probe for the socket
        path, end = on_disk(re.search(r"/home/agent/\S+", text)[0]), time.monotonic() + 5
        while not path.exists() and time.monotonic() < end:
            time.sleep(0.02)
        return 0
    words = shlex.split(text)
    if words[0].startswith("TC_TEST="):         # the test step's container runs only the test command
        os.environ["TC_TEST"] = words.pop(0).removeprefix("TC_TEST=")
    if words[0] == "docker":
        return docker(words[3:])
    with node() as state:
        if words[0] == "install":
            state["dirs"].append(words[-1])
            on_disk(words[-1]).mkdir(parents=True, exist_ok=True)
        elif words[:2] == ["rm", "-f"]:
            for path in words[3:]:
                on_disk(path).unlink(missing_ok=True)
        elif words[0] == "rmdir":
            with contextlib.suppress(OSError):
                on_disk(words[-1]).rmdir()
            state["dirs"] = [d for d in state["dirs"] if on_disk(d).exists()]
    return 0


def main(argv):
    with node() as state:
        count = state["count"] = state.get("count", 0) + 1
    text = "tunnel" if "-R" in argv else argv[-1]
    note_pid(os.getpid())
    with open(ROOT / "steps", "a") as steps:
        steps.write(f"{count} {text[:600]}\n")
    with open(ROOT / "argv", "a") as whole:
        whole.write(json.dumps(argv) + "\n")
    hold(text, "before")
    if (ROOT / "fail").exists() and (ROOT / "fail").read_text() in text:
        print(f"fake node: {text[:40]} failed", file=sys.stderr)
        return 255
    if (ROOT / "slow").exists():
        delays = [line.split(" ", 1) for line in (ROOT / "slow").read_text().splitlines()]
        time.sleep(next((float(seconds) for seconds, slow in delays if slow in text), 0))
    if text == "tunnel":
        hold(text, "after")
        tunnel(argv)
    code = remote(text)
    hold(text, "after")
    return code


if __name__ == "__main__":
    parts = {"test-container": test_container, "tunnel-text": lambda argv: tunnel_text(argv[0])}
    sys.exit(parts[sys.argv[1]](sys.argv[2:]) if sys.argv[1] in parts else main(sys.argv[1:]))
