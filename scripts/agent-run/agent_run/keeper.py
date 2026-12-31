"""The keeper: one detached process per run on the caller's machine (#14589).

Why: `start` must return at once, and something must hold the link to the node while the agent works.
What: it builds the checkout, prepares the node, holds the one long command (heartbeats, a `stop` request, the model
socket) and settles the run. If it dies, its end of the link closes and the node ends the agent by itself.
Test: `tests.test_flow`.
"""

from __future__ import annotations

import json
import os
import queue
import shutil
import subprocess
import tarfile
import tempfile
import threading
import time
from pathlib import Path
from typing import IO

from .agents import AGENTS
from .backend import Backend, BackendError
from .direct import node_program
from .rundir import Run, RunDir, State
from .settle import CUT_S, SETTLE_S, kept_until, settle

NODE = Path(__file__).resolve().parent.parent / "node"
BEAT_S = 1.0
RETRY_S = 30.0              # between two tries to reach a node that is away
SLACK_S = 900.0             # setup, kill and patch on the node, on top of the agent's own limit


def checkout_tar(repo: str, sha: str, out: Path) -> None:
    """The files of the commit, as git checks them out, with no repository, no ignore rule and no uncommitted file."""
    with tempfile.TemporaryDirectory(prefix="agent-run-") as tmp:
        env = {**os.environ, "GIT_INDEX_FILE": f"{tmp}/index"}
        git = ["git", "-C", repo]
        (Path(tmp) / "tree").mkdir()
        subprocess.run([*git, "read-tree", sha], env=env, check=True, capture_output=True)
        subprocess.run([*git, "checkout-index", "-a", f"--prefix={tmp}/tree/"], env=env, check=True,
                       capture_output=True)
        subprocess.run(["tar", "--no-xattrs", "-cf", str(out), "-C", f"{tmp}/tree", "."], check=True,
                       capture_output=True, env={**os.environ, "COPYFILE_DISABLE": "1"})


def bundle(run: Run, task: str, tmp: Path) -> Path:
    """Everything the node needs, as one tar in `tmp`."""
    agent = AGENTS[run["agent"]](task, run["model"])
    spec = {"command": agent.command, "env": agent.env, "url_variable": agent.url_variable,
            "agent_exe": run["agent_exe"], "wall_s": run["wall_s"], "silence_s": run["silence_s"],
            "keep_s": run["keep_s"], "cpus": run["cpus"], "mem": run["mem"],
            "box_limit": run["box_limit"], "patch_limit": run["patch_limit"], "disk_free": run["disk_free"]}
    (tmp / "spec.json").write_text(json.dumps(spec))
    checkout_tar(run["repo"], run["sha"], tmp / "base.tar")
    (tmp / "supervisor.py").write_bytes(node_program())
    shutil.copyfile(NODE / "bridge.py", tmp / "bridge.py")
    if run["agent_file"]:
        shutil.copyfile(run["agent_file"], tmp / "agent")
    with tarfile.open(tmp / "bundle.tar", mode="w") as tar:
        for name in ("spec.json", "base.tar", "supervisor.py", "bridge.py", "agent"):
            if (tmp / name).is_file():
                info = tarfile.TarInfo(name)        # no owner and no time of this machine
                info.size, info.mode = (tmp / name).stat().st_size, 0o700 if name == "agent" else 0o600
                with open(tmp / name, "rb") as f:
                    tar.addfile(info, f)
    return tmp / "bundle.tar"


def read_events(stream: IO[bytes], events: queue.Queue[str]) -> None:
    """Pass on the node's events; `closed` when the link has ended."""
    for line in stream:
        try:
            events.put(str(json.loads(line)["event"]))
        except (ValueError, KeyError, TypeError):
            continue
    events.put("closed")


def hold(rd: RunDir, state: State, proc: subprocess.Popen[bytes], begin: float, limit_s: float) -> None:
    """Heartbeats until the node says `done`, the link closes, or the last limit passes."""
    assert proc.stdin and proc.stdout
    events: queue.Queue[str] = queue.Queue()
    threading.Thread(target=read_events, args=(proc.stdout, events), daemon=True).start()
    limit = time.monotonic() + limit_s
    while time.monotonic() < limit:
        try:
            proc.stdin.write(b"stop\n" if (rd.path / "stop").exists() else b".\n")
            proc.stdin.flush()
            rd.beat()
        except OSError:
            break
        try:
            event = events.get(timeout=BEAT_S)
        except queue.Empty:
            continue
        if event in ("done", "closed"):
            break
        if event == "started":
            state["phase"], state["setup_s"] = "running", round(time.monotonic() - begin, 3)
            rd.write_json("state.json", state)


def end_link(proc: subprocess.Popen[bytes]) -> None:
    """Close the link and see it end, so that no tunnel stays."""
    try:
        if proc.stdin:
            proc.stdin.close()
    except OSError:
        pass
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()


def keep(backend: Backend, rd: RunDir, lock_fd: int) -> None:
    """One run from the setup to `result.json`. The caller has passed on the run's lock."""
    begin = time.monotonic()
    run, state = rd.run(), rd.state()
    try:
        rd.write_json("state.json", state)
        with tempfile.TemporaryDirectory(dir=rd.path, prefix="bundle-") as tmp:
            with open(bundle(run, (rd.path / "task.txt").read_text(encoding="utf-8"), Path(tmp)), "rb") as f:
                backend.prepare(rd.run_id, f)
        state["launched"] = True                # before the start: a run is never taken for one that did not start
        rd.write_json("state.json", state)
        proc = backend.run(rd.run_id, run["model_socket"])
        state["ssh_pid"] = proc.pid
        rd.write_json("state.json", state)
        try:
            hold(rd, state, proc, begin, run["wall_s"] + SLACK_S)
        finally:
            end_link(proc)
    except BackendError as exc:
        state["error"] = str(exc)
    except (OSError, subprocess.SubprocessError) as exc:
        state["error"] = f"{type(exc).__name__} on the caller's machine"
    state["phase"] = "ending"
    rd.write_json("state.json", state)
    collect(backend, rd, lock_fd)


def collect(backend: Backend, rd: RunDir, lock_fd: int) -> None:
    """Settle the run; while the node is away, ask again until it has deleted the work. Between two tries the lock is
    free, so that `result` can ask too. The wall clock counts: a sleeping machine stops the other one."""
    window_s = rd.run()["silence_s"] + SETTLE_S
    held: int | None = lock_fd
    while True:
        if held is not None:
            limit = kept_until(rd) + CUT_S + window_s
            if settle(backend, rd, window_s)["work"] != "not collected" or time.time() > limit:
                return
            os.close(held)
            window_s = 0.0
        time.sleep(RETRY_S)
        held = rd.lock()
