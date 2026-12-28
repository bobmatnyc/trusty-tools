"""The keeper: one detached process per run on the caller's machine (#14589).

Why: `start` must return at once, and something must hold the link to the node while the agent works.
What: it builds the checkout, prepares the node, holds the one long command (heartbeats, a `stop` request, the model
socket) and settles the run. If it dies, its end of the link closes and the node ends the agent by itself.
Test: `tests.test_flow`.
"""

from __future__ import annotations

import io
import json
import os
import queue
import subprocess
import tarfile
import tempfile
import threading
import time
from pathlib import Path
from typing import IO

from .agents import AGENTS
from .backend import Backend, BackendError
from .rundir import Run, RunDir, State
from .settle import SETTLE_S, settle

NODE = Path(__file__).resolve().parent.parent / "node"
BEAT_S = 1.0
SLACK_S = 900.0             # setup, kill and patch on the node, on top of the agent's own limit


def checkout_tar(repo: str, sha: str) -> bytes:
    """The files of the commit, as git checks them out, with no repository, no ignore rule and no uncommitted file."""
    with tempfile.TemporaryDirectory(prefix="agent-run-") as tmp:
        env = {**os.environ, "GIT_INDEX_FILE": f"{tmp}/index"}
        git = ["git", "-C", repo]
        (Path(tmp) / "tree").mkdir()
        subprocess.run([*git, "read-tree", sha], env=env, check=True, capture_output=True)
        subprocess.run([*git, "checkout-index", "-a", f"--prefix={tmp}/tree/"], env=env, check=True,
                       capture_output=True)
        return subprocess.run(["tar", "--no-xattrs", "-cf", "-", "-C", f"{tmp}/tree", "."], check=True, capture_output=True,
                              env={**os.environ, "COPYFILE_DISABLE": "1"}).stdout


def bundle(run: Run, task: str) -> bytes:
    """Everything the node needs, as one tar."""
    agent = AGENTS[run["agent"]](task, run["model"])
    spec = {"command": agent.command, "env": agent.env, "url_variable": agent.url_variable,
            "agent_exe": run["agent_exe"], "wall_s": run["wall_s"], "silence_s": run["silence_s"],
            "keep_s": run["keep_s"], "cpus": run["cpus"], "mem": run["mem"]}
    files = {"spec.json": json.dumps(spec).encode(), "base.tar": checkout_tar(run["repo"], run["sha"]),
             "supervisor.py": (NODE / "supervisor.py").read_bytes(), "bridge.py": (NODE / "bridge.py").read_bytes()}
    if run["agent_file"]:
        files["agent"] = Path(run["agent_file"]).read_bytes()
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w") as tar:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size, info.mode = len(data), 0o700 if name == "agent" else 0o600
            tar.addfile(info, io.BytesIO(data))
    return out.getvalue()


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


def keep(backend: Backend, rd: RunDir) -> None:
    """One run from the setup to `result.json`. The caller has passed on the run's lock."""
    begin = time.monotonic()
    run, state = rd.run(), rd.state()
    try:
        rd.write_json("state.json", state)
        backend.prepare(rd.run_id, bundle(run, (rd.path / "task.txt").read_text(encoding="utf-8")))
        proc = backend.run(rd.run_id, run["model_socket"])
        state["launched"], state["ssh_pid"] = True, proc.pid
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
    settle(backend, rd, run["silence_s"] + SETTLE_S)
