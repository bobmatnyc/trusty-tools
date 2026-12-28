"""The verbs of agent-run: start, status, stop, result (#14589).

Why: the PM calls these through Bash, each in a new process.
What: `start` checks its input, starts the keeper and prints the run id. The others read the run folder, and settle the
run themselves when its keeper is gone. Exit codes: 0 ok, all work here and clean, 1 another end, 2 refused,
3 still running, 4 ok but the cleanup is not proven.
Test: `tests.test_refusals`, `tests.test_flow`.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import stat
import subprocess
import sys
import time
from pathlib import Path

from .agents import AGENTS
from .backend import Backend, BackendError
from .direct import DirectNode, ssh_env
from .keeper import keep
from .rundir import Run, RunDir, new_run_id
from .settle import SETTLE_S, blank, read_result, settle

BACKENDS: dict[str, type[Backend]] = {"evo": DirectNode}
PASSED_ON = ("TC_NODE_HOST", "TC_KNOWN_HOSTS", "AGENT_RUNS_DIR", "AGENT_RUN_SSH", "LANG")
TASK_LIMIT = 100_000        # Linux takes 128 KiB in one argument


UNITS = {"M": 1024 ** 2, "G": 1024 ** 3}


class Refused(Exception):
    """The input is not usable; nothing was started."""


def seconds(text: str) -> float:
    value = float(text)
    if not (math.isfinite(value) and 0 < value <= 86400):
        raise argparse.ArgumentTypeError("must be above 0 and at most 86400")
    return value


def cpus(text: str) -> float:
    value = float(text)
    if not (math.isfinite(value) and 0 < value <= 64):
        raise argparse.ArgumentTypeError("must be above 0 and at most 64")
    return value


def memory(text: str) -> str:
    if not re.fullmatch(r"[1-9][0-9]*[MG]", text):
        raise argparse.ArgumentTypeError("must look like 8G or 512M")
    return text


def size(text: str) -> int:
    return int(memory(text)[:-1]) * UNITS[text[-1]]


def parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="agent-run", description="Run one agent on a node.")
    sub = p.add_subparsers(dest="verb", required=True)
    s = sub.add_parser("start", help="start a run; prints the run id")
    s.add_argument("--place", choices=sorted(BACKENDS), required=True)
    s.add_argument("--repo", required=True, help="path of a local git repository that has the commit")
    s.add_argument("--sha", required=True, help="the full commit id")
    s.add_argument("--task-file", required=True)
    s.add_argument("--agent", choices=sorted(AGENTS), default="claude-bash")
    exe = s.add_mutually_exclusive_group(required=True)
    exe.add_argument("--agent-exe", default="", help="absolute path of the agent's program on the node")
    exe.add_argument("--agent-file", default="", help="a program here, copied to the node for this run")
    s.add_argument("--model", default="us.anthropic.claude-sonnet-5-5")
    s.add_argument("--model-socket", required=True, help="unix socket here through which the model is reached")
    s.add_argument("--wall-s", type=seconds, default=3600.0, help="the agent's time limit")
    s.add_argument("--silence-s", type=seconds, default=30.0, help="the node ends the agent after this silence")
    s.add_argument("--keep-s", type=seconds, default=86400.0, help="how long the node keeps work nobody fetched")
    s.add_argument("--cpus", type=cpus, default=4.0)
    s.add_argument("--mem", type=memory, default="8G")
    s.add_argument("--box-limit", type=size, default="20G", help="most data in the agent's folder on the node")
    s.add_argument("--patch-limit", type=size, default="64M", help="most data in the patch, and in one new file")
    s.add_argument("--disk-free", type=size, default="5G", help="the run ends when the node's disk has less than this")
    for verb in ("status", "stop", "result"):
        sub.add_parser(verb).add_argument("run_id")
    k = sub.add_parser("_keep")
    k.add_argument("run_id")
    k.add_argument("lock_fd", type=int)
    return p


def socket_path(text: str) -> str:
    path = os.path.realpath(text)
    try:
        good = stat.S_ISSOCK(os.stat(path).st_mode)
    except OSError:
        good = False
    if not good or ":" in path or any(c.isspace() for c in path):
        raise Refused("--model-socket is not a unix socket with a plain path; the model is reached in no other way")
    return path


def checked(a: argparse.Namespace, run_id: str) -> tuple[Run, str]:
    """The run's record and the task text, or `Refused`."""
    socket = socket_path(a.model_socket)
    try:
        task = Path(a.task_file).read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        raise Refused("--task-file cannot be read as text") from None
    if not task.strip() or "\0" in task or len(task.encode()) > TASK_LIMIT:
        raise Refused(f"the task must hold text, no NUL, and at most {TASK_LIMIT} bytes")
    repo = os.path.realpath(a.repo)
    if not re.fullmatch(r"[0-9a-f]{40}", a.sha) or subprocess.run(
            ["git", "-C", repo, "cat-file", "-e", f"{a.sha}^{{commit}}"], capture_output=True, check=False).returncode:
        raise Refused("--sha is not a full commit id of --repo")
    if a.agent_exe and not re.fullmatch(r"/[A-Za-z0-9._/-]+", a.agent_exe):
        raise Refused("--agent-exe must be a plain absolute path on the node")
    if a.agent_file and not os.path.isfile(a.agent_file):
        raise Refused("--agent-file is not a file")
    if a.silence_s < 5:
        raise Refused("--silence-s must be at least 5")
    return {"run_id": run_id, "place": a.place, "agent": a.agent, "model": a.model, "repo": repo, "sha": a.sha,
            "model_socket": socket, "agent_exe": a.agent_exe,
            "agent_file": os.path.realpath(a.agent_file) if a.agent_file else "", "wall_s": a.wall_s,
            "silence_s": a.silence_s, "keep_s": a.keep_s, "cpus": a.cpus, "mem": a.mem,
            "box_limit": a.box_limit, "patch_limit": a.patch_limit, "disk_free": a.disk_free}, task


def start(a: argparse.Namespace) -> int:
    BACKENDS[a.place]().check()
    rd = RunDir(new_run_id())
    run, task = checked(a, rd.run_id)
    rd.path.mkdir(parents=True, mode=0o700)
    rd.write_json("run.json", run)
    rd.write("task.txt", task.encode())
    fd = rd.lock()
    if fd is None:
        raise Refused("the new run folder is locked")
    env = ssh_env() | {n: os.environ[n] for n in PASSED_ON if n in os.environ}
    main_file = str(Path(__file__).resolve().parent.parent / "agent-run")
    with open(rd.path / "keeper.log", "wb") as log:
        subprocess.Popen([sys.executable, "-I", "-B", main_file, "_keep", rd.run_id, str(fd)], pass_fds=(fd,),
                         env=env, cwd="/", stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
    os.close(fd)
    print(rd.run_id)
    return 0


def status(rd: RunDir) -> int:
    """The state as it is known here; it does not ask the node."""
    done = read_result(rd)
    if done:
        print(json.dumps({"run_id": rd.run_id, "status": done["status"], "phase": "ended", "work": done["work"],
                          "cleanup": done["cleanup"]["result"]}))
        return 0
    fd = rd.lock()
    if fd is None:
        print(json.dumps({"run_id": rd.run_id, "status": "running", "phase": rd.state()["phase"]}))
        return 0
    os.close(fd)
    print(json.dumps({"run_id": rd.run_id, "status": "unreachable", "phase": "keeper gone",
                      "next": "agent-run result fetches the work and cleans up"}))
    return 0


def result(rd: RunDir, wait_s: float) -> int:
    """Print the result; settle the run first if it has no keeper. `wait_s`: how long to wait for a live keeper."""
    limit = time.monotonic() + wait_s
    while (fd := rd.lock()) is None:
        if time.monotonic() >= limit:
            print(json.dumps(blank(rd, "running", rd.state()["phase"], "not collected"), indent=2))
            return 3
        time.sleep(0.2)
    run = rd.run()
    out = settle(BACKENDS[run["place"]](), rd, run["silence_s"] + SETTLE_S)
    os.close(fd)
    print(json.dumps(out, indent=2, allow_nan=False))
    if out["status"] != "ok" or out["work"] not in ("saved", "saved_except_ignored"):
        return 1
    return 0 if out["cleanup"]["result"] == "clean" else 4


def stop(rd: RunDir) -> int:
    """Ask the keeper to stop, wait for the end, print the result."""
    (rd.path / "stop").touch()
    return result(rd, 180.0)


def main() -> int:
    a = parser().parse_args()
    try:
        if a.verb == "start":
            return start(a)
        rd = RunDir(a.run_id)
        if not (rd.path / "run.json").is_file():
            raise Refused("no such run")
        if a.verb == "_keep":
            os.set_inheritable(a.lock_fd, False)
            keep(BACKENDS[rd.run()["place"]](), rd, a.lock_fd)
            return 0
        return {"status": status, "stop": stop, "result": lambda r: result(r, 0.0)}[a.verb](rd)
    except (Refused, BackendError, ValueError) as exc:
        print(f"agent-run: {exc}", file=sys.stderr)
        return 2
