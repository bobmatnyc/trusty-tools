"""Regenerate the commit hook goldens from the frozen Python (#12282).

Usage: python3 -I gen.py <architect>/scripts
Each case runs in a fresh temporary git repo built the way
tests/commit_hooks_parity.rs builds it (same env, same dates), so commit
ids match; paths under the repo are written as <REPO> and commit ids as <SHA>.
"""
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, sys.argv[1])
ENV = {"GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1", "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.com",
       "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.com", "GIT_AUTHOR_DATE": "2026-11-16T12:00:00Z",
       "GIT_COMMITTER_DATE": "2026-11-16T12:00:00Z"}
os.environ.update(ENV)
import commit_hooks  # noqa: E402
import track_events  # noqa: E402,F401  (record_event imports it from sys.modules)


def git(repo, *args):
    subprocess.run(["git", *args], cwd=repo, check=True, capture_output=True)


def make_repo(case):
    repo = os.path.realpath(tempfile.mkdtemp())
    git(repo, "init", "-q")
    il = os.path.join(repo, "local", "il", ".trusty-mpm", "datg")
    shutil.copytree(os.path.join(HERE, "il"), il)
    db = os.path.join(repo, "local", "cache", "tasks.db")
    if not case.get("no_db"):
        os.makedirs(os.path.dirname(db))
        conn = sqlite3.connect(db)
        conn.executescript(open(os.path.join(HERE, "msgs.sql")).read())
        conn.commit()
        conn.close()
    if case.get("prior"):
        git(repo, "commit", "-q", "--no-verify", "--allow-empty", "-m", case["prior"])
    return repo, db, il


def run_commit_msg(case):
    repo, db, il = make_repo(case)
    path = os.path.join(repo, "MSG")
    with open(path, "w", newline="") as f:
        f.write(case["msg"])
    import io
    err, real = io.StringIO(), sys.stderr
    sys.stderr = err
    try:
        rc = commit_hooks.commit_msg(path, repo, db, il)
    finally:
        sys.stderr = real
    msg = open(path, newline="").read()
    shutil.rmtree(repo)
    return {"name": case["name"], "rc": rc, "stderr": err.getvalue(), "msg": msg}


def run_worker():
    repo, db, il = make_repo({})
    with open(os.path.join(repo, "a.txt"), "w") as f:
        f.write("a")
    os.makedirs(os.path.join(repo, "dir"))
    with open(os.path.join(repo, "dir", "b.txt"), "w") as f:
        f.write("b")
    git(repo, "add", "a.txt", "dir/b.txt")
    git(repo, "commit", "-q", "--no-verify", "-m", "feat: worker (zz-Tab@1116)")
    sha = subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, capture_output=True, text=True).stdout.strip()
    scripts = tempfile.mkdtemp()
    for n in ("datg.py", "task_progress.py"):
        shutil.copy(os.path.join(HERE, "scripts", n), scripts)
    commit_hooks.HERE, commit_hooks.DB_PATH = scripts, db
    rc = commit_hooks.post_commit_worker(repo)
    conn = sqlite3.connect(db)
    rows = conn.execute("SELECT ts, kind, real, task, session, msg_id, ref, src FROM events").fetchall()
    conn.close()
    calls = open(os.path.join(repo, "datg-calls.jsonl")).read().replace(repo, "<REPO>").replace(sha[:9], "<SHA9>")
    progress = open(os.path.join(repo, "progress-calls.txt")).read()
    shutil.rmtree(repo)
    shutil.rmtree(scripts)
    return {"rc": rc, "events": [[r if r != sha else "<SHA>" for r in row] for row in rows], "datg_calls": calls, "progress": progress}


def install_texts():
    import importlib.util
    spec = importlib.util.spec_from_file_location("ich", os.path.join(sys.argv[1], "install-commit-hooks.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    repo = os.path.realpath(tempfile.mkdtemp())
    git(repo, "init", "-q")
    import contextlib
    import io
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        mod.install(repo)
    hooks = os.path.join(repo, ".git", "hooks")
    res = {"stdout": out.getvalue().replace(repo, "<REPO>")}
    for n in ("commit-msg", "post-commit"):
        p = os.path.join(hooks, n)
        res[n] = open(p).read().replace(repo, "<REPO>")
        res[n + "-exec"] = bool(os.stat(p).st_mode & 0o111 == 0o111)
    shutil.rmtree(repo)
    return res


def neutral(v):
    """The script names its own ledger's example id; the port names the fixture ledger's (code zz)."""
    if isinstance(v, str):
        return re.sub(r"\b[a-z]{2}-T5n\b", "zz-T5n", v)
    if isinstance(v, list):
        return [neutral(x) for x in v]
    if isinstance(v, dict):
        return {k: neutral(x) for k, x in v.items()}
    return v


cases = json.load(open(os.path.join(HERE, "cases.json")))
out = {
    "commit_msg": [run_commit_msg(c) for c in cases["commit_msg"]],
    "il_note": [commit_hooks.il_note(c["sha"], c["paths"]) for c in cases["il_note"]],
    "worker": run_worker(),
    "install": install_texts(),
}
with open(os.path.join(HERE, "expected.json"), "w") as f:
    json.dump(neutral(out), f, indent=1)
    f.write("\n")
