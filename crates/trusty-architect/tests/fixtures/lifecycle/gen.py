"""Records the project-lifecycle goldens for tests/lifecycle_parity.rs (#12287).

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py, never the in-repo python/ copy) and drives
project_lifecycle.py, project_lifecycle_ports.py and dashboard_lifecycle.py on synthetic worlds, as the
scripts' own test does: git is real (a temp repo with a local bare remote, fixed author and dates, so every
SHA repeats), and gh, tmux, tm, trusty-search and trusty-memory are a FakePorts. Each case is a list of ops
the Rust test replays verbatim; every `exec` op records the plan (`--json` text), the render text, the
on_step events and the exit code, and the case ends with the world: the state file, the ledger, each
memory manifest, which paths exist, the removed indexes, the pushes and the remote's refs. The temp dir is
written as <W>; a confirm token is written as <TOKEN>, and `token` is the fingerprint of the plan with its
root and target scrubbed. `cli` records the argparse paths (help and usage errors), which run no port.
Every user, owner, project, palace and index below is made up.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
EXPORT = os.path.dirname(SRC)
sys.path.insert(0, SRC)
import project_lifecycle as pl  # noqa: E402
import project_lifecycle_ports as plp  # noqa: E402
import dashboard_lifecycle as dlc  # noqa: E402
import dashboard_secrets as dsec  # noqa: E402

SOURCE = freeze_source.source(CHECKOUT, FREEZE, [], SRC)
NOW = 1_800_000_000
GIT_ENV = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid", "GIT_COMMITTER_NAME": "t",
           "GIT_COMMITTER_EMAIL": "t@example.invalid", "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull,
           "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z", "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z"}
ENV = {**os.environ, **GIT_ENV}


def git(cwd, *args):
    r = subprocess.run(["git", "-C", cwd, *args], capture_output=True, text=True, env=ENV)
    assert r.returncode == 0, (args, r.stderr)
    return r.stdout.strip()


class FakePorts(plp.Ports):
    def __init__(self, w, root):
        super().__init__(mpm_root=os.path.join(w, "mpm"), palaces_dir=os.path.join(w, "palaces"), now=lambda: NOW)
        self.w, self.root, self.tmux, self.sessions, self.swallow_push, self.owner = w, root, [], [], False, "o"
        self.indexes = [{"id": "proj", "roots": [root]}, {"id": "other", "roots": [os.path.join(w, "elsewhere")]}]
        self.removed, self.calls, self.search_error, self.sessions_error = [], [], None, None
        self.gate = None

    def registered(self):
        return [{"name": "proj", "path": self.root, "owner": self.owner, "repo": "proj" if self.owner else None}]

    def record(self, alias):
        return {}

    def tmux_paths(self):
        if self.gate is not None:
            self.gate.wait(10)
        return list(self.tmux)

    def tm_sessions(self):
        if self.sessions_error:
            raise RuntimeError(self.sessions_error)
        return [dict(s) for s in self.sessions]

    def git_net(self, root, args, cfg, timeout=300):
        self.calls.append(list(args))
        if self.swallow_push and args[0] == "push":
            return 0, "", ""
        return plp.run(["git", "-C", root] + list(args), env=ENV, timeout=60)

    def git(self, root, args, timeout=120):
        return plp.run(["git", "-C", root] + list(args), env=ENV, timeout=60)

    def gh_config_dir(self, owner, record):
        return "/fake/gh"

    def remote_ok(self, url, label):
        return None if url else "no origin"

    def gh_reach(self, label, cfg):
        return True, ""

    def search_indexes(self):
        if self.search_error:
            raise RuntimeError(self.search_error)
        return [dict(i) for i in self.indexes]

    def search_remove(self, index_id):
        self.removed.append(index_id)
        self.indexes = [i for i in self.indexes if i["id"] != index_id]
        return True, ""

    def palace_vectors(self, name):
        return 7

    def memory_version(self):
        return "trusty-memory 0.0-test"

    def palace_compact_measure(self, name):
        return True, "dry-run ok"


def world():
    w = os.path.realpath(tempfile.mkdtemp())
    remote, root = os.path.join(w, "remote.git"), os.path.join(w, "work", "o", "proj")
    subprocess.run(["git", "init", "-q", "--bare", "-b", "main", remote], check=True, env=ENV)
    os.makedirs(root)
    git(root, "init", "-q", "-b", "main")
    git(root, "remote", "add", "origin", remote)
    commit(root, "a.txt", "one")
    git(root, "push", "-q", "-u", "origin", "main")
    pal = os.path.join(w, "palaces", "o-proj")
    os.makedirs(pal)
    for name, body in (("kg.redb", "graph"), ("recall.redb", "recall")):
        with open(os.path.join(pal, name), "w") as f:
            f.write(body)
    with open(os.path.join(pal, "palace.json"), "w") as f:
        json.dump({"id": "o-proj", "data_dir": pal}, f)
    return w, root


def commit(root, name, text):
    with open(os.path.join(root, name), "w") as f:
        f.write(text)
    git(root, "add", name)
    git(root, "commit", "-q", "-m", "c " + name)


def where(w, root, rel):
    return root if rel == "root" else os.path.join(w, rel)


def sub(v, w):
    if isinstance(v, str):
        return v.replace("<W>", w)
    if isinstance(v, list):
        return [sub(x, w) for x in v]
    if isinstance(v, dict):
        return {k: sub(x, w) for k, x in v.items()}
    return v


def scrub(text, w):
    return text.replace(w, "<W>") if isinstance(text, str) else text


def scrubbed_token(plan, w):
    if not plan.get("token"):
        return None
    return pl._fingerprint(dict(plan, root=scrub(plan["root"], w), target=scrub(plan["target"], w)))


def snapshot(w, root, ctx, ports):
    def text(p):
        if not os.path.exists(p):
            return None
        with open(p, encoding="utf-8") as f:
            return scrub(f.read(), w)
    mans = {}
    for dp, dirs, fs in os.walk(os.path.join(w, "mem")):
        dirs.sort()
        for fn in sorted(fs):
            if fn == "ARCHIVE-MANIFEST.json":
                mans[os.path.relpath(os.path.join(dp, fn), w)] = text(os.path.join(dp, fn))
    paths = ["work/o/proj", "archives/o/proj", "archives/_no-github/proj", "palaces/o-proj/kg.redb"]
    refs = subprocess.run(["git", "-C", os.path.join(w, "remote.git"), "show-ref"], capture_output=True, text=True, env=ENV).stdout
    return {"state": text(ctx.state), "ledger": text(ctx.ledger), "manifests": mans,
            "exists": {p: os.path.exists(os.path.join(w, p)) for p in paths}, "removed": ports.removed,
            "pushes": [c for c in ports.calls if c[0] == "push"], "net": [c[0] for c in ports.calls], "remote_refs": refs}


def run_case(c):
    w, root = world()
    try:
        ports = FakePorts(w, root)
        events = []
        ctx = pl.Ctx(ports, archive_root=os.path.join(w, "archives"), memory_root=os.path.join(w, "mem"),
                     state=os.path.join(w, "state.json"), ledger=os.path.join(w, "ledger.jsonl"),
                     on_step=lambda s: events.append([s["step"], s["status"], scrub(s["detail"], w)]))
        results, last_token = [], None
        for op in c["ops"]:
            k, a = op[0], op[1:]
            if k == "commit":
                commit(where(w, root, a[0]), a[1], a[2])
            elif k == "git":
                git(where(w, root, a[0]), *sub(list(a[1:]), w))
            elif k == "clone_other":
                subprocess.run(["git", "clone", "-q", os.path.join(w, "remote.git"), os.path.join(w, "other")], check=True, env=ENV)
            elif k == "write":
                p = where(w, root, a[0])
                os.makedirs(os.path.dirname(p), exist_ok=True)
                with open(p, "w") as f:
                    f.write(sub(a[1], w))
            elif k == "mkdir":
                os.makedirs(where(w, root, a[0]))
            elif k == "rename":
                os.rename(where(w, root, a[0]), where(w, root, a[1]))
            elif k == "rmdir":
                os.rmdir(where(w, root, a[0]))
            elif k == "ports":
                setattr(ports, a[0], sub(a[1], w))
            elif k == "exec":
                verb, ref, live, token, confirm = a
                token = last_token if token == "<DRY>" else token
                del events[:]
                plan = pl.execute(ctx, verb, ref, live=live, token=token, confirm_name=confirm)
                if not live:
                    last_token = plan["token"]
                js = json.dumps(plan, indent=2, sort_keys=True)
                rd = pl.render(plan)
                if plan["token"]:
                    js, rd = js.replace(plan["token"], "<TOKEN>"), rd.replace(plan["token"], "<TOKEN>")
                results.append({"json": scrub(js, w), "render": scrub(rd, w), "token": scrubbed_token(plan, w),
                                "events": list(events), "exit": 0 if plan["ok"] else 2})
            else:
                raise SystemExit("unknown op %r" % k)
        return dict(c, results=results, after=snapshot(w, root, ctx, ports))
    finally:
        shutil.rmtree(w)


def X(verb, ref, live=False, token=None, confirm=None):
    return ["exec", verb, ref, live, token, confirm]


CASES = [
    {"name": "clean-archive-dry-then-live", "ops": [X("archive", "o/proj"), X("archive", "o/proj", True, "<DRY>")]},
    {"name": "plan-verb-is-archive-dry", "ops": [X("archive", "O/Proj")]},
    {"name": "dirty-tree-refused", "ops": [["write", "work/o/proj/wip.txt", "x"], X("archive", "o/proj", True)]},
    {"name": "dirty-tree-many-files", "ops": [["write", "work/o/proj/w%d.txt" % i, "x"] for i in range(8)] + [X("archive", "o/proj")]},
    {"name": "unpushed-branch-and-tag", "ops": [["git", "root", "checkout", "-q", "-b", "feat"], ["commit", "root", "b.txt", "two"],
                                                ["git", "root", "tag", "v1"], ["git", "root", "checkout", "-q", "main"],
                                                ["commit", "root", "c.txt", "ahead"], X("archive", "o/proj"), X("archive", "o/proj", True)]},
    {"name": "diverged-branch", "ops": [["clone_other"], ["commit", "other", "r.txt", "remote side"], ["git", "other", "push", "-q", "origin", "main"],
                                        ["commit", "root", "l.txt", "local side"], X("archive", "o/proj", True)]},
    {"name": "behind-branch", "ops": [["clone_other"], ["commit", "other", "r.txt", "remote side"], ["git", "other", "push", "-q", "origin", "main"],
                                      X("archive", "o/proj")]},
    {"name": "tag-diverged", "ops": [["git", "root", "tag", "v1"], ["git", "root", "push", "-q", "origin", "v1"], ["commit", "root", "d.txt", "d"],
                                     ["git", "root", "push", "-q", "origin", "main"], ["git", "root", "tag", "-f", "v1"], X("archive", "o/proj")]},
    {"name": "live-session-tmux", "ops": [["ports", "tmux", ["<W>/work/o/proj/src"]], X("archive", "o/proj")]},
    {"name": "tmux-sibling-is-not-inside", "ops": [["ports", "tmux", ["<W>/work/o/proj-sibling"]], X("archive", "o/proj")]},
    {"name": "tm-session-stopped-ignored", "ops": [["ports", "sessions", [{"name": "tm-proj", "state": "stopped", "cwd": "<W>/work/o/proj"}]],
                                                   X("archive", "o/proj")]},
    {"name": "tm-session-live", "ops": [["ports", "sessions", [{"name": "tm-proj", "state": "active", "cwd": "<W>/work/o/proj"}]],
                                        X("archive", "o/proj", True)]},
    {"name": "tm-session-by-source-id", "ops": [["ports", "sessions", [{"name": "tm-x", "state": "Idle", "source_id": "O/PROJ"},
                                                                        {"name": "tm-y", "deleted": True, "cwd": "<W>/work/o/proj"}]],
                                                X("archive", "o/proj")]},
    {"name": "sessions-unreadable", "ops": [["ports", "sessions_error", "tm sessions ls failed: boom"], X("archive", "o/proj")]},
    {"name": "search-unreadable", "ops": [["ports", "search_error", "trusty-search list failed: down"], X("archive", "o/proj")]},
    {"name": "index-shared", "ops": [["ports", "indexes", [{"id": "mix", "roots": ["<W>/work/o/proj", "<W>/elsewhere"]}]], X("archive", "o/proj")]},
    {"name": "archive-target-exists", "ops": [["mkdir", "archives/o/proj"], X("archive", "o/proj", True)]},
    {"name": "memory-archive-exists", "ops": [["mkdir", "mem/o/proj/o-proj"], X("archive", "o/proj")]},
    {"name": "pinned-palace", "ops": [["write", "palaces/zz-pin/palace.json", '{"data_dir": "<W>/palaces/zz-pin"}'],
                                      ["write", "work/o/proj/.trusty-tools/trusty-memory.yaml", "palace: 'ZZ-Pin'  # pinned\n"],
                                      ["git", "root", "add", "-A"], ["git", "root", "commit", "-q", "-m", "pin"],
                                      ["git", "root", "push", "-q", "origin", "main"], X("archive", "o/proj"), X("archive", "o/proj", True)]},
    {"name": "palace-data-dir-mismatch", "ops": [["write", "palaces/o-proj/palace.json", '{"data_dir": "<W>/elsewhere"}'],
                                                 X("archive", "o/proj", True)]},
    {"name": "stale-token", "ops": [X("archive", "o/proj"), ["commit", "root", "late.txt", "after"], ["git", "root", "push", "-q", "origin", "main"],
                                    X("archive", "o/proj", True, "<DRY>")]},
    {"name": "literal-wrong-token", "ops": [X("archive", "o/proj", True, "0000000000000000")]},
    {"name": "not-registered-and-root-missing", "ops": [X("archive", "o/nope"), ["rename", "work/o/proj", "work/o/proj-gone"], X("archive", "o/proj")]},
    {"name": "stash", "ops": [["write", "work/o/proj/a.txt", "changed"], ["git", "root", "stash", "-q"], X("archive", "o/proj")]},
    {"name": "detached-head", "ops": [["git", "root", "checkout", "-q", "--detach"], ["commit", "root", "e.txt", "e"], X("archive", "o/proj")]},
    {"name": "detached-worktree", "ops": [["git", "root", "worktree", "add", "-q", "--detach", "<W>/wt"], X("archive", "o/proj")]},
    {"name": "worktree-removed-on-sync", "ops": [["git", "root", "worktree", "add", "-q", "-b", "side", "<W>/wt2"],
                                                 X("archive", "o/proj"), X("archive", "o/proj", True)]},
    {"name": "no-github-archive", "ops": [["ports", "owner", None], ["git", "root", "remote", "remove", "origin"], ["git", "root", "tag", "v1"],
                                          X("archive", "proj"), X("archive", "proj", True, "<DRY>")]},
    {"name": "no-github-other-checks", "ops": [["ports", "owner", None], ["git", "root", "remote", "remove", "origin"],
                                               ["write", "work/o/proj/wip.txt", "x"], ["ports", "tmux", ["<W>/work/o/proj"]],
                                               ["mkdir", "archives/_no-github/proj"], X("archive", "proj")]},
    {"name": "decommission-no-registry-url", "ops": [["ports", "owner", None], X("decommission", "proj", True, None, "proj")]},
    {"name": "decommission-no-origin", "ops": [["git", "root", "remote", "remove", "origin"], X("decommission", "o/proj", True, None, "proj")]},
    {"name": "decommission-branch-missing-on-remote", "ops": [["git", "root", "checkout", "-q", "-b", "feat"], ["commit", "root", "b.txt", "two"],
                                                              ["git", "root", "checkout", "-q", "main"], ["ports", "swallow_push", True],
                                                              X("decommission", "o/proj", True, None, "o/proj")]},
    {"name": "decommission-name-then-delete", "ops": [X("decommission", "o/proj"), X("decommission", "o/proj", True, None, "wrong"),
                                                      X("decommission", "o/proj", True, None, " PROJ "), X("restore", "o/proj")]},
    {"name": "archive-twice-and-restore", "ops": [X("archive", "o/proj", True), X("archive", "o/proj"), X("restore", "o/proj"),
                                                  ["mkdir", "work/o/proj"], X("restore", "proj"), ["rmdir", "work/o/proj"],
                                                  X("restore", "o/proj", True, "<DRY>"), X("restore", "o/proj")]},
    {"name": "restore-archive-missing", "ops": [X("archive", "o/proj", True), ["rename", "archives/o/proj", "gone"], X("restore", "o/proj")]},
]


# ---------------------------------------------------------------- dashboard_lifecycle

def _tok(r):
    rep = r.get("reply")
    if isinstance(rep, dict) and isinstance(rep.get("token"), str):
        rep["token"] = "<TOKEN>"
    if isinstance(rep, dict) and isinstance(rep.get("body"), dict) and isinstance(rep["body"].get("token"), str):
        rep["body"]["token"] = "<TOKEN>"
    return r


class _Srv:
    def __init__(self, mode, lc):
        self.config, self.lifecycle, self.server_address = {"mode": mode}, lc, ("127.0.0.1", 8123)
        self.secrets = type("S", (), {"token": "csrf-test"})()


class _H:
    def __init__(self, srv, headers, body):
        self.server, self.command, self.headers, self.body, self.reply = srv, "POST", headers, body, None
        import io
        self.rfile = io.BytesIO(body.encode())

    def _send(self, status, payload):
        self.reply = {"status": status, "body": payload}

    def _err(self, status, code, message):
        self._send(status, {"error": message, "code": code})


def handle(lc, w, mode, parts, body, csrf=True):
    srv = _Srv(mode, lc)
    headers = {"Origin": "http://127.0.0.1:8123", "Host": "127.0.0.1:8123", "Content-Type": "application/json",
               "Content-Length": str(len(body.encode()))}
    if csrf:
        headers["X-Dash-Secrets-CSRF"] = "csrf-test"
    verb = parts[0] if len(parts) == 1 else ""
    guard = dsec.refusal("POST", "session" if verb == "session" else "list" if verb in dlc.VERBS else "", headers, 8123,
                         frozenset(), lambda h, p, n: True, lambda o, p, n: True, "csrf-test")
    h = _H(srv, headers, sub(body, w))
    dlc.handle(h, parts, lambda h_, p, n: True, lambda o, p, n: True)
    rep = json.loads(scrub(json.dumps(h.reply), w))
    return {"guard": list(guard) if guard else None, **rep}


A = {"action": "archive", "project": "o/proj"}
DASH = [
    {"name": "check-refuses-bad-requests", "ops": [["plan", {"action": "nuke", "project": "o/proj"}], ["plan", {"action": "archive"}],
                                                   ["plan", {"action": "archive", "project": "   "}], ["plan", {"action": "archive", "project": 7}],
                                                   ["plan", {"action": "archive", "project": "x" * 201}], ["status", {"action": "restore", "project": "o/proj"}]]},
    {"name": "plan-is-dry-with-token", "ops": [["plan", A], ["plan", {"action": "decommission", "project": " o/proj "}]]},
    {"name": "run-needs-token", "ops": [["run", A], ["run", dict(A, token="")], ["run", dict(A, token=5)]]},
    {"name": "run-busy-then-done", "ops": [["gate"], ["run", dict(A, token="ignored-by-mismatch")], ["run", {"action": "restore", "project": "o/x", "token": "t"}],
                                           ["status", A], ["release"], ["wait"], ["status", A], ["status", {"action": "archive", "project": "O/PROJ"}]]},
    {"name": "run-live-archive", "ops": [["plan", A], ["run", dict(A, token="<PLAN>")], ["wait"], ["status", A]]},
    {"name": "run-decommission-wrong-name", "ops": [["run", {"action": "decommission", "project": "o/proj", "token": "<PLAN>", "confirm": "nope"}], ["wait"],
                                                    ["status", {"action": "decommission", "project": "o/proj"}]]},
    {"name": "handle-routes", "ops": [["handle", "session", ["plan"], "{}"], ["handle", "architect", ["session"], "{}", False],
                                      ["handle", "architect", ["nuke"], "{}"], ["handle", "architect", ["plan", "x"], "{}"],
                                      ["handle", "architect", ["plan"], "{}", False], ["handle", "architect", ["plan"], "not json"],
                                      ["handle", "architect", ["plan"], "[1]"], ["handle", "architect", ["plan"], ""],
                                      ["handle", "architect", ["plan"], json.dumps(A)], ["handle", "architect", ["status"], json.dumps(A)]]},
]


def run_dash_with_plan_token(c):
    # The plan token depends on <W>; resolve <PLAN> inside the same world by planning first.
    w, root = world()
    try:
        ports = FakePorts(w, root)
        mk = lambda: pl.Ctx(ports, archive_root=os.path.join(w, "archives"), memory_root=os.path.join(w, "mem"),
                            state=os.path.join(w, "state.json"), ledger=os.path.join(w, "ledger.jsonl"))
        token = pl.execute(mk(), "archive", "o/proj")["token"]
        dtoken = pl.execute(mk(), "decommission", "o/proj")["token"]
        done = threading.Semaphore(0)
        lc = dlc.Lifecycle(ctx_factory=mk, on_done=done.release)
        out = []
        for op in c["ops"]:
            k, a = op[0], op[1:]
            if k == "gate":
                ports.gate = threading.Event()
            elif k == "release":
                ports.gate.set()
            elif k == "wait":
                if not done.acquire(timeout=30):
                    raise SystemExit("run did not finish")
                out.append({"op": "wait"})
            elif k in ("plan", "run", "status"):
                b = sub(a[0], w)
                if isinstance(b, dict) and b.get("token") == "<PLAN>":
                    b = dict(b, token=dtoken if b.get("action") == "decommission" else token)
                try:
                    r = getattr(lc, k)(b)
                    out.append({"op": k, "reply": json.loads(scrub(json.dumps(r), w))})
                except dsec.Refused as e:
                    out.append({"op": k, "refused": [e.status, e.code, str(e)]})
            elif k == "handle":
                out.append({"op": k, "reply": handle(lc, w, *a)})
            else:
                raise SystemExit("unknown op %r" % k)
        return dict(c, results=[_tok(r) for r in out], after=snapshot(w, root, mk(), ports))
    finally:
        shutil.rmtree(w)


def run_cli(args):
    w = os.path.realpath(tempfile.mkdtemp())
    try:
        p = subprocess.run([sys.executable, "-I", os.path.join(SRC, "project_lifecycle.py"), *args], capture_output=True, text=True,
                           env={"PATH": "/usr/bin:/bin", "HOME": w}, cwd=w, timeout=30)
        return {"args": args, "stdout": p.stdout, "stderr": p.stderr, "code": p.returncode}
    finally:
        shutil.rmtree(w)


CLI = [["-h"], ["nuke", "x"], ["archive"], ["archive", "a", "b"], ["plan", "o/p", "--live"], ["--bogus", "archive", "x"],
       ["archive", "x", "--confirm"]]

rows = [run_case(c) for c in CASES]
cli = [run_cli(a) for a in CLI]
dash = [run_dash_with_plan_token(c) for c in DASH]
remote = [{"url": u, "label": l, "result": plp.Ports.remote_ok(None, u, l)} for u, l in (
    ("git@github.com:o/proj.git", "o/proj"), ("https://GitHub.com/O/Proj.GIT/", "o/proj"), ("https://github.com/o/other", "o/proj"),
    ("https://gitlab.com/o/proj", "o/proj"), ("", "o/proj"), (None, "o/proj"), ("https://github.com/o/a/b", "o/b"),
    ("https://github.com/o/.git", "o/.git"), ("ssh://git@github.com/o/proj.git\n", "o/proj"), ("https://github.com/o/pr oj", "o/pr oj"))]
print(json.dumps({"source": SOURCE, "now": NOW, "git_env": GIT_ENV, "cases": rows, "dash": dash, "cli": cli, "remote_ok": remote}, indent=1, ensure_ascii=False))
shutil.rmtree(EXPORT)
