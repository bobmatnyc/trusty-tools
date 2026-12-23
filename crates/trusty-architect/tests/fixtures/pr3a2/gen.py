"""Record the PR3a-2 read-view goldens from the frozen Python (#12717).

Usage: python3 -I -B gen.py <architect checkout> <freeze commit>
Writes golden.json beside this file.

The frozen `scripts/` tree is extracted to a temp dir with freeze_source.extract (nothing is
written to the checkout). Every input is synthetic: the tree below is written under a fresh temp
root, and `$ROOT` stands for that root in the golden. Each case runs the server's own code path:

- `build`:       dashboard_build.build(NOW, days, repos=[], context=build_context.read(...)) with
                 ALERTS, MCP, the gate runner log and ACTIONS_IL pointed into the tree (so tail_lines,
                 worktree_branch and il_action_lines run for real) and datg.read_acts' clock at NOW.
- `build_items`: build(NOW, 7)["items"], the cancel route's build_lookup (no context).
- `brief_rows`:  Handler._brief_rows over a dir Store of the tree (list_briefs, brief_rows,
                 mark_for_you), brief_ids.REGISTRY and ARCHITECT_BRIEFS_ARCHIVE in the tree.
- `media_rows`:  Handler._media(type=diagram,image,file) over a fresh copy of the same store.

The gate host's name dashboard_build.py hard-codes is rewritten to "GATE" in the loaded source and
the owner label to "Owner" (the Rust side takes both from the rig), as tests/fixtures/tasks_w3d2/
gen_build.py does. The gate runner log's constant is renamed RUNNER_LOG in the loaded source.

Every brief lives in the architect project's local/briefs folder, and the archived brief under
alpha, so no fixture path names a docs briefs folder (the public-leak BRIEF_PATH pattern). The
other project has no brief folder, which covers the missing-folder walk.
Tests: tests/dashboard_live_views_pr3a2.rs.
"""
import hashlib
import json
import os
import re
import shutil
import sys
import tempfile
import types
from datetime import datetime, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
for k in ("DATG_STATE_DIR", "DATG_SESSION", "TMUX_PANE", "ILIO_PROJECT", "ARCHITECT_SESSION"):
    os.environ.pop(k, None)
os.environ["DASHBOARD_FORMAT"] = "dir"
os.environ["CLAUDE_CONFIG_DIR"] = tempfile.mkdtemp()

NOW = 1795176000.0   # 2026-11-20T12:00:00Z
M = 1795000000       # file mtimes count up from here

# ---- the synthetic tree: path -> {"repeat": text, "count": 1, "mtime": s} ($ROOT expanded) ----
def f(text, dt):
    return {"repeat": text, "count": 1, "mtime": M + dt}


def act(ts, who, what):
    return json.dumps({"t": ts, "kind": "act", "ts": ts, "who": who, "what": what})


ALERTS = "\n".join([
    json.dumps({"ts": "2026-11-20T11:00:00Z", "kind": "pm_message", "detail": "sender=tm-a GATE gate green on #120."}),
    json.dumps({"ts": "2026-11-20T11:10:00Z", "kind": "pm_message", "detail": "sender=tm-b GATE gate RED; fail"}),
    "not json",
]) + "\n"
MCP = json.dumps({"ts": "2026-11-20T10:30:00Z", "text": "PR org-a/alpha#10 merged"}) + "\n"
JOBS = "\n".join([
    "start=2026-11-20T09:00:00Z end=2026-11-20T09:30:00Z host=gate-1 key=k1 rc=0 path=$ROOT/wt/plain args=cargo test",
    "start=2026-11-20T09:40:00Z end=2026-11-20T09:50:00Z host=gate-1 key=k2 rc=1 path=$ROOT/wt/linked args=clippy",
    "start=2026-11-20T10:00:00Z host=gate-2 key=k3 path=$ROOT/wt/detached args=check",
    "start=2026-11-20T10:10:00Z end=2026-11-20T10:11:00Z key=k4 rc=0 path=$ROOT/wt/odd args=fmt",
    "start=2026-11-20T10:20:00Z end=2026-11-20T10:21:00Z key=k5 rc=0 path=$ROOT/wt/gone args=doc",
]) + "\n"
ACTS = "\n".join([
    act("2026-11-20T10:40Z", "arch", "released org-a/alpha v1.2"),
    act("2026-11-01T10:40Z", "arch", "older than the window"),
]) + "\n"

FILES = {
    "inbox/alerts.jsonl": f(ALERTS, 1),
    "inbox/mcp-messages.jsonl": f(MCP, 2),
    "jobs.log": f(JOBS, 3),
    "il/.trusty-mpm/datg/log.jsonl": f(ACTS, 4),
    "wt/plain/.git/HEAD": f("ref: refs/heads/feat/issue-42-x\n", 5),
    "wt/linked/.git": f("gitdir: $ROOT/gitdirs/linked\n", 6),
    "gitdirs/linked/HEAD": f("ref: refs/heads/fix_123\n", 7),
    "wt/detached/.git/HEAD": f("0123456789abcdef0123456789abcdef01234567\n", 8),
    "wt/odd/.git": f("not a gitdir line\n", 9),
    "arch/local/briefs/2026-11-01-plan.md": f("# MB0a01: Plan one\n\nThe plan has five words.\n", 10),
    "arch/local/briefs/notes.md": f("<!-- for-owner -->\n# Owner notes\n\nRead this first.\n", 20),
    "arch/local/briefs/sub/deep.md": f("---\ntitle: x\n---\n# Deep brief\n<!-- replaces: MB0a01 -->\nbody\n", 30),
    "arch/local/briefs/.hidden/skip.md": f("# Hidden\n", 40),
    "arch/local/briefs/leaked-secrets.md": f("# Prose about secrets\n", 50),
    "arch/local/briefs/app.env.md": f("# Denied\n", 60),
    "arch/local/briefs/no-heading.md": f("just text\n", 70),
    "arch/docs/flow.mmd": f("graph TD; A-->B\n", 80),
    "arch/local/briefs/2026-10-10-old.md": f("# MB0a02: Old brief\n", 90),
    "arch/local/briefs/readme.txt": f("not a brief\n", 100),
    "alpha/docs/pic.png": f("PNG", 110),
    "alpha/docs/data.json": f("{}\n", 120),
    "alpha/deliver/report.md": f("# Report body heading\n\nsome words here\n", 130),
    "archive/alpha/local/briefs/moved.md": f("# MB0a04: Moved brief\n", 140),
    "tree/local/briefs/registry.jsonl": f("\n".join([
        json.dumps({"id": "MB0a03", "project": "alpha", "path": "deliver/report.md", "title": "Report",
                    "created": "2026-10-05T08:00:00Z", "replaces": ["MB0a02"]}),
        json.dumps({"id": "MB0a05", "project": "alpha", "path": "../outside.md"}),
        json.dumps({"id": "MB0a06", "project": "nowhere", "path": "x.md"}),
        json.dumps({"id": "MB0a01", "for_owner": True}),
    ]) + "\n", 150),
}
STORE = {"items": [
    {"id": "D01", "version": 1, "data": {"kind": "decision", "status": "open", "title": "Read briefs/sub/deep.md",
                                         "created": "2026-11-20T09:00:00Z"}},
    {"id": "T02", "version": 1, "data": {"kind": "task", "status": "done", "title": "see MB0a02"}},
]}
PROJECTS = {"architect": "$ROOT/arch", "alpha": "$ROOT/alpha"}
ENV = {"ILIO_PROJECT": "$ROOT/il"}


def expand(s, root):
    return s.replace("$ROOT", root)


def materialize(root):
    for rel, spec in FILES.items():
        p = os.path.join(root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as fh:
            fh.write(expand(spec["repeat"], root) * spec["count"])
        os.utime(p, (spec["mtime"], spec["mtime"]))
    for coll, docs in STORE.items():   # dashboard_store._render, as live_views_support::write_store
        d = os.path.join(root, "tree", "store", coll)
        os.makedirs(d, exist_ok=True)
        for doc in docs:
            body = dict(doc["data"], version=doc["version"])
            with open(os.path.join(d, doc["id"] + ".json"), "w", encoding="utf-8") as fh:
                fh.write(json.dumps(body, indent=2, sort_keys=True, ensure_ascii=False) + "\n")


def fresh():
    root = os.path.realpath(tempfile.mkdtemp())
    materialize(root)
    return root


# ---- the frozen modules ----
import datg  # noqa: E402
import build_context  # noqa: E402
import brief_ids  # noqa: E402

path = os.path.join(SRC, "dashboard_build.py")
src = open(path, encoding="utf-8").read()
src = re.sub(r'"[A-Z]{3} gate', '"GATE gate', src)
src = re.sub(r'"[A-Z]{3} %s: %s"', '"GATE %s: %s"', src)
src = re.sub(r"\b[A-Z]{3}_LOG\b", "RUNNER_LOG", src)   # the gate runner log's constant
db = types.ModuleType("dashboard_build")
db.__file__ = path
exec(compile(src, path, "exec"), db.__dict__)

_read_acts = datg.read_acts
datg.read_acts = lambda project, since_s=None, **kw: _read_acts(
    project, since_s, now=datetime.fromtimestamp(NOW, timezone.utc), **{k: v for k, v in kw.items() if k != "now"})

import importlib.util  # noqa: E402

spec = importlib.util.spec_from_file_location("dashboard_serve", os.path.join(SRC, "dashboard-serve.py"))
serve = importlib.util.module_from_spec(spec)
spec.loader.exec_module(serve)
ds = serve.ds


def neutral(text):
    text = re.sub(r'"[A-Z][a-z]+: (?=[DAB][0-9])', '"Owner: ', text)
    return re.sub(r"\b[A-Z]{3} (?=evo-)", "GATE ", text)


def shrink(text, root):
    return text.replace(root, "$ROOT")


def build_case(days, with_context):
    root = fresh()
    db.ALERTS = os.path.join(root, "inbox", "alerts.jsonl")
    db.MCP = os.path.join(root, "inbox", "mcp-messages.jsonl")
    db.RUNNER_LOG = os.path.join(root, "jobs.log")
    db.ACTIONS_IL = os.path.join(root, "il")
    db._branch_cache.clear()
    db._live.update(at=0, repos=[])
    ctx = None
    if with_context:
        store = ds.Store(os.path.join(root, "tree", "store"))
        projects = {k: expand(v, root) for k, v in PROJECTS.items()}
        ctx = build_context.read(store, os.path.join(root, "arch-il"), lambda: projects, os.path.join(root, "il-schedule.json"), NOW)
    out = db.build(NOW, days, repos=[], cache_dir=None, context=ctx)
    shutil.rmtree(root)
    return neutral(shrink(json.dumps(out if with_context else out["items"]), root))


class Obj:
    pass


def handler(root, store_copy):
    srv = Obj()
    srv.config = {"mode": "architect"}
    srv.store = ds.Store(store_copy)
    projects = {k: expand(v, root) for k, v in PROJECTS.items()}
    srv.projects = lambda: projects
    h = Obj()
    h.server = srv
    return h


def view_case(kind):
    root = fresh()
    brief_ids.REGISTRY = os.path.join(root, "tree", "local", "briefs", "registry.jsonl")
    os.environ["ARCHITECT_BRIEFS_ARCHIVE"] = os.path.join(root, "archive")
    h = handler(root, os.path.join(root, "tree", "store"))
    if kind == "brief_rows":
        out = serve.Handler._brief_rows(h)
    else:
        out = serve.Handler._media(h, {"type": ["diagram,image,file"]})
    shutil.rmtree(root)
    return shrink(json.dumps(out), root)


def provenance():
    """The golden's source record: the frozen commit and one sha1 over the synthetic inputs.

    #12717: no per-script blob ids. They hash live Architect files, and the script names
    trip secret scanners; the commit id alone pins the frozen code.
    """
    commit = freeze_source._git(CHECKOUT, "rev-parse", FREEZE + "^{commit}").decode().strip()
    inputs = json.dumps({"files": FILES, "store": STORE, "projects": PROJECTS, "env": ENV},
                        sort_keys=True).encode()
    return {"repo": freeze_source.REPO, "commit": commit, "inputs_sha1": hashlib.sha1(inputs).hexdigest()}


golden = {
    "source": provenance(),
    "now": NOW, "files": FILES, "store": STORE, "projects": PROJECTS, "env": ENV,
    "cases": [
        {"name": "build", "days": 1, "expected": build_case(1, True)},
        {"name": "build_days_clamped", "days": 30, "expected": build_case(30, True)},
        {"name": "build_items", "expected": build_case(7, False)},
        {"name": "brief_rows", "expected": view_case("brief_rows")},
        {"name": "media_rows", "want": ["diagram", "file", "image"], "expected": view_case("media_rows")},
    ],
}
with open(os.path.join(HERE, "golden.json"), "w", encoding="utf-8") as out:
    json.dump(golden, out, indent=1)
    out.write("\n")
