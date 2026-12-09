"""Record the refresh-layer goldens from the frozen dashboard_build.py (#12471 item a).

Usage: python3 -I record.py <architect>/scripts
Writes cases.json (the scripted inputs) and expected.json (what the Python returned).

Everything the script reaches outside itself is replaced: gh (subprocess.Popen), the clock
(time.time), tmux and git (the `run` argument of live_repos), and the cache directory (a temp
dir). The rig names the script hard-codes are replaced by neutral ones: the priority repo is
org-a/alpha, the second gh config owner is org-b, the config dirs are <cfg-a> and <cfg-b>.
The pool runs one worker so the persisted file's repo order is the submission order.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import types

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, sys.argv[1])
import dashboard_build as db  # noqa: E402

T0 = 1700000000.5
CLOCK = [T0]
db.time.time = lambda: CLOCK[0]
db.os.killpg = lambda pid, sig: None
db.PRIORITY = ("org-a/alpha",)

# The per-owner gh config rig, found by shape rather than by name: the one
# module-level owner set, then the two ~/.config/gh-* directories in source
# order (the owner set's directory first, the default second).
OWNER_SETS = [k for k, v in vars(db).items() if k.endswith("_OWNERS") and isinstance(v, set)]
GH_DIRS = [k for k, v in vars(db).items()
           if isinstance(v, str) and v.startswith(os.path.expanduser("~/.config/gh-"))]
assert len(OWNER_SETS) == 1 and len(GH_DIRS) == 2, (len(OWNER_SETS), len(GH_DIRS))
setattr(db, OWNER_SETS[0], {"org-b"})
setattr(db, GH_DIRS[0], "<cfg-b>")
setattr(db, GH_DIRS[1], "<cfg-a>")
db.POOL = 1
sys.stderr = open(os.devnull, "w")

RUN_FIELDS = db.RUN_FIELDS


def run(i, status="completed", concl="success", branch="feat/x-12", sha="s0", created="2023-11-14T20:00:00Z", wf="CI"):
    return {"databaseId": i, "displayTitle": "t%d" % i, "status": status, "conclusion": concl, "headBranch": branch,
            "headSha": sha, "event": "push", "createdAt": created, "startedAt": created, "updatedAt": created,
            "url": "https://example.invalid/r/%d" % i, "workflowName": wf}


def pr(n, state="OPEN", branch="feat/x-12", oid="s1", merged=None, moid=None):
    return {"number": n, "title": "PR %d" % n, "body": "Refs #%d" % (n + 100), "headRefName": branch, "headRefOid": oid,
            "url": "https://example.invalid/pr/%d" % n, "state": state, "mergedAt": merged,
            "mergeCommit": {"oid": moid} if moid else None, "statusCheckRollup": []}


def out(v):
    return {"out": json.dumps(v)}


def m(*parts):
    return list(parts)


def rate_cases():
    errs = ["API rate limit exceeded; resets at 1700003600", "rate limit; reset at: 2023-11-14T23:00:00Z",
            "rate limit exceeded, retry after 90 seconds", "Rate Limit. Try again in 5 min", "try again after 30s",
            "TRY AGAIN AT 1700009999123", "rate limit", "", "retry after 10 ms", "resets at = 2023-13-01T00:00:00Z",
            "reset at 2023-11-14t23:00:00z", "resets at: 12 minutes", "retry after 7sec, then", "retry after   :  45 s",
            "reset at x, retry after 20 s", "retry after ٣٠ s", "RESETS AT 2023-11-14T23:00:00Z"]
    return {"name": "rate_reset_at", "steps": [{"op": "rate_reset_at", "err": e, "now": T0} for e in errs]}


def gh_case():
    script = [
        [m("pr list", "-R org-a/alpha"), [out([pr(1)])]],
        [m("run list", "-R org-b/beta"), [{"out": "  \n"}]],
        [m("run list", "-R org-a/err"), [{"code": 1, "err": "  HTTP 502: bad gateway " + "x" * 200 + "\n"}]],
        [m("run list", "-R org-a/tmo"), [{"timeout": True}]],
        [m("run list", "-R org-a/os"), [{"os": [2, "No such file or directory"]}]],
        [m("run list", "-R org-a/bad"), [{"out": "{not json"}]],
        [m("api", "repos/org-b/beta/actions/runs/7/jobs"), [out({"jobs": []})]],
        [m("pr list", "-R org-a/rl"), [{"code": 1, "err": "GraphQL: API rate limit exceeded for user. It resets at 1700003600."}]],
        [m("run list", "-R org-a/alpha"), [out([])]],
    ]
    st = [
        {"op": "gh_json", "repo": "org-a/alpha", "args": ["pr", "list", "--state", "open"]},
        {"op": "gh_json", "repo": "org-b/beta", "args": ["run", "list"]},
        {"op": "gh_json", "repo": "org-a/err", "args": ["run", "list"]},
        {"op": "gh_json", "repo": "org-a/tmo", "args": ["run", "list"]},
        {"op": "gh_json", "repo": "org-a/os", "args": ["run", "list"]},
        {"op": "gh_json", "repo": "org-a/bad", "args": ["run", "list"]},
        {"op": "gh_json", "repo": "org-b/beta", "args": ["api", "repos/org-b/beta/actions/runs/7/jobs?per_page=100"], "api": True},
        {"op": "backing_off", "now": T0},
        {"op": "gh_json", "repo": "org-a/rl", "args": ["pr", "list"]},
        {"op": "backing_off", "now": T0},
        {"op": "gh_json", "repo": "org-a/alpha", "args": ["run", "list"]},
        {"op": "backing_off", "now": 1700003600.0},
        {"op": "clock", "t": 1700003600.5},
        {"op": "backing_off", "now": None},
        {"op": "gh_json", "repo": "org-a/alpha", "args": ["run", "list"]},
    ]
    return {"name": "gh_json", "gh": script, "steps": st}


def gql_case():
    script = [[m("run list"), [out([])]], [m("pr list"), [out([])]]]
    st = [
        {"op": "gql_room", "now": T0},
        {"op": "gql_spend_n", "now": T0, "n": 41},
        {"op": "gql_room", "now": T0},
        {"op": "gh_json", "repo": "org-a/alpha", "args": ["pr", "list"]},
        {"op": "gh_json", "repo": "org-a/alpha", "args": ["run", "list"]},
        {"op": "gql_room", "now": T0 + 3599},
        {"op": "gql_room", "now": T0 + 3600},
    ]
    return {"name": "gql_budget", "gh": script, "steps": st}


def gql_hour_case():
    calls = [T0 - 100] * 298 + [T0 - 50, "x", None, 7]
    seed = json.dumps({"schema": 2, "repos": {}, "rate_until": 0, "gql_calls": calls})
    st = [
        {"op": "fetch_all", "repos": [], "now": T0, "wait": True},
        {"op": "gql_room", "now": T0},
        {"op": "gql_spend_n", "now": T0, "n": 2},
        {"op": "gql_room", "now": T0 + 3500},
        {"op": "gql_room", "now": T0 + 3550},
    ]
    return {"name": "gql_hour", "cache": True, "seed": seed, "steps": st}


def ttl_case():
    lists = [[], [run(1)], [run(1), run(2, status="in_progress", concl="")], [{"databaseId": 3}], [run(4, status="queued")]]
    return {"name": "ttl", "steps": [{"op": "ttl", "runs": x} for x in lists]}


def merge_case():
    old = [run(i, created="2023-11-14T%02d:00:00Z" % (i % 24)) for i in range(150)]
    new = [run(i, status="in_progress", created="2023-11-15T00:%02d:00Z" % (i % 60)) for i in range(140, 200)]
    small_old = [run(1, created="2023-11-14T01:00:00Z"), {"databaseId": 2}, run(3, created="2023-11-14T03:00:00Z")]
    small_new = [run(3, status="in_progress", created="2023-11-14T03:00:00Z"), run(4, created="2023-11-14T01:00:00Z")]
    st = [{"op": "merge_runs", "old": small_old, "new": small_new}, {"op": "merge_runs", "old": old, "new": new},
          {"op": "merge_runs", "old": [], "new": []}]
    return {"name": "merge_runs", "steps": st}


ALPHA_RUNS = [run(11, status="in_progress", concl="", sha="s1"), run(12, sha="s9", wf="Release binaries")]
BETA_RUNS = [run(21, sha="b1"), run(22, sha="zz", wf="Publish")]


def persist_load_case():
    row = [T0 - 5, [run(1, status="in_progress", concl="")], [pr(5)], {"prs_at": T0 - 5, "jobs": {}, "releases": [], "errors": []}]
    seed = json.dumps({"schema": 2, "rate_until": T0 + 600, "gql_calls": [T0 - 10, "x", T0 - 20],
                       "repos": {"org-a/alpha": row, "org-a/short": [1, 2, 3]}})
    script = [[m("run list", "-R org-a/alpha"), [out(ALPHA_RUNS)]], [m("run list", "-R org-a/short"), [out([])]],
              [m("pr list"), [out([])]], [m("api"), [out({"jobs": [{"name": "build", "status": "completed", "x": 1}]})]],
              [m("release list"), [out([])]]]
    st = [
        {"op": "fetch_all", "repos": ["org-a/alpha", "org-a/short"], "now": T0, "wait": True},
        {"op": "backing_off", "now": T0},
        {"op": "gql_room", "now": T0},
        {"op": "file"},
        {"op": "clock", "t": T0 + 601},
        {"op": "fetch_all", "repos": ["org-a/alpha", "org-a/short"], "now": T0 + 601, "wait": True},
        {"op": "file"},
    ]
    return {"name": "persist_load", "cache": True, "seed": seed, "gh": script, "steps": st}


def persist_bad_cases():
    fresh = json.dumps({"schema": 1, "repos": {"org-b/beta": [T0, [run(9)], [], {}]}})
    out_cases = []
    for name, seed in (("persist_corrupt", "{not json"), ("persist_schema", fresh), ("persist_list", "[1, 2]"),
                       ("persist_bytes", None)):
        script = [[m("run list", "-R org-b/beta"), [{"code": 1, "err": "HTTP 500"}]]]
        st = [{"op": "fetch_all", "repos": ["org-b/beta"], "now": T0, "wait": True}, {"op": "file"}, {"op": "tmp_files"}]
        c = {"name": name, "cache": True, "seed": seed, "gh": script, "steps": st}
        if seed is None:
            c["seed_hex"] = "ff7b"   # not UTF-8
        out_cases.append(c)
    return out_cases


def persist_blocked_case():
    script = [[m("run list"), [out([run(31)])]], [m("pr list"), [out([])]]]
    st = [{"op": "fetch_all", "repos": ["org-b/beta"], "now": T0, "wait": True}, {"op": "file"}, {"op": "tmp_files"}]
    return {"name": "persist_blocked", "cache": True, "block": True, "gh": script, "steps": st}


def fallback_case():
    script = [
        [m("run list", "-R org-b/beta"), [out(BETA_RUNS), {"code": 1, "err": "HTTP 500: server error"}]],
        [m("pr list", "--state open", "-L 40"), [{"code": 1, "err": "HTTP 504: Gateway Timeout"}]],
        [m("pr list", "--state open", "-L 20"), [out([pr(7, oid="b1")])]],
        [m("pr list", "--state merged"), [out([pr(6, state="MERGED", merged="2023-11-14T19:00:00Z", moid="zz"), pr(7)])]],
        [m("pr list", "--state closed"), [out([])]],
        [m("api", "runs/21/jobs"), [out({"jobs": [{"name": "test", "status": "completed", "conclusion": "success",
                                                   "started_at": "a", "completed_at": "b", "runner_name": "r", "labels": ["x"]}]})]],
        [m("api", "runs/22/jobs"), [out([])]],
        [m("release list"), [out([{"tagName": "v1", "publishedAt": "2023-11-14T18:00:00Z", "isPrerelease": False}])]],
        [m("release view", "v1"), [out({"tagName": "v1", "url": "https://example.invalid/rel/v1",
                                        "assets": [{"name": "a.tgz", "size": 10, "x": 1}]})]],
    ]
    st = [{"op": "fetch_all", "repos": ["org-b/beta"], "now": T0, "wait": True},
          {"op": "clock", "t": T0 + 301},
          {"op": "fetch_all", "repos": ["org-b/beta"], "now": T0 + 301, "wait": True},
          {"op": "fetch_with_prior", "repo": "org-b/beta"}]
    return {"name": "fallback", "gh": script, "steps": st}


def multi_case():
    script = [
        [m("run list", "-R org-a/alpha"), [out(ALPHA_RUNS)]],
        [m("pr list", "-R org-a/alpha", "--state open"), [out([pr(1, oid="s1")])]],
        [m("pr list", "-R org-a/alpha"), [out([])]],
        [m("api", "org-a/alpha/actions/runs/11/"), [out({"jobs": [{"name": "build", "status": "in_progress"}]})]],
        [m("api", "org-a/alpha/actions/runs/12/"), [{"code": 1, "err": "HTTP 404"}]],
        [m("release list", "-R org-a/alpha"), [out([])]],
        [m("run list", "-R org-b/beta"), [out([run(21, sha="b1")])]],
        [m("pr list", "-R org-b/beta"), [out([])]],
        [m("run list", "-R org-a/delta"), [{"code": 1, "err": "HTTP 401: Bad credentials"}]],
    ]
    repos = ["org-a/alpha", "org-b/beta", "org-a/gamma", "org-a/delta"]
    st = [{"op": "fetch_all", "repos": repos, "now": T0, "wait": True},
          {"op": "clock", "t": T0 + 30},
          {"op": "fetch_all", "repos": repos, "now": T0 + 30, "wait": True},
          {"op": "file"}]
    return {"name": "multi", "cache": True, "raise": {"org-a/gamma": "boom"}, "gh": script, "steps": st}


def ttl_expiry_case():
    script = [[m("run list", "-R org-a/alpha"), [out(ALPHA_RUNS)]], [m("run list", "-R org-b/beta"), [out([run(21, sha="b1")])]],
              [m("pr list"), [out([])]], [m("api"), [out({"jobs": []})]], [m("release list"), [out([])]]]
    repos = ["org-a/alpha", "org-b/beta"]
    st = []
    for dt in (0, 59, 60, 299, 300, 600, 661):
        st += [{"op": "clock", "t": T0 + dt}, {"op": "fetch_all", "repos": repos, "now": T0 + dt, "wait": True}]
    return {"name": "ttl_expiry", "gh": script, "steps": st}


def backoff_case():
    script = [[m("run list", "-R org-a/alpha"), [{"code": 1, "err": "API rate limit exceeded, retry after 120 seconds"}, out([])]],
              [m("run list", "-R org-b/beta"), [out([run(21)])]], [m("pr list"), [out([])]], [m("release list"), [out([])]],
              [m("api"), [out({"jobs": []})]]]
    repos = ["org-a/alpha", "org-b/beta"]
    st = []
    for dt in (0, 60, 121, 301):
        st += [{"op": "clock", "t": T0 + dt}, {"op": "fetch_all", "repos": repos, "now": T0 + dt, "wait": True},
               {"op": "backing_off", "now": None}]
    return {"name": "backoff", "gh": script, "steps": st}


def raise_cases():
    script = [[m("run list", "-R org-b/beta"), [{"code": 1, "err": "rate limit, resets at 2023-13-01T00:00:00Z"}]],
              [m("run list", "-R org-a/dict"), [out({"a": 1})]], [m("run list", "-R org-a/nonum"), [out([run(41)])]],
              [m("pr list", "-R org-a/nonum", "--state open"), [out([{"title": "no number"}])]],
              [m("pr list"), [out([])]], [m("release list"), [out([])]]]
    st = [{"op": "fetch_all", "repos": ["org-a/dict", "org-a/nonum", "org-b/beta"], "now": T0, "wait": True},
          {"op": "backing_off", "now": None}]
    return {"name": "raises", "gh": script, "steps": st}


def live_case():
    tmux = "\n".join(["tm-a\t/p/a", "tm-b\t/p/b", "other\t/p/c", "tm-c\t", "tm-d\t/p/a", "notab", "tm-e\t/p/e",
                      "tm-f\t/p/f", "tm-g\t/p/g", "tm-h\t/p/h", "tm-i\t/p/i\twith tab"]) + "\n"
    git = {"/p/a": {"out": "ssh.github.com:org-b/beta.git\n"}, "/p/b": {"out": "https://github.com/org-a/alpha"},
           "/p/e": {"code": 128, "err": "fatal: not a git repository"}, "/p/f": {"os": [2, "No such file or directory"]},
           "/p/g": {"out": "https://gitlab.com/x/y.git\n"}, "/p/h": {"out": "github-work:org-c/zeta.git  \n"},
           "/p/i\twith tab": {"out": "https://github.com/org-c/a.b-c_d.git.git\n"}}
    good = {"tmux": {"out": tmux}, "git": git}
    st = [{"op": "live_repos", "now": T0, "script": good},
          {"op": "live_repos", "now": T0 + 59, "script": good},
          {"op": "live_repos", "now": T0 + 60, "script": {"tmux": {"code": 1, "err": "no server running on /tmp/x\n"}}},
          {"op": "live_repos", "now": T0 + 61, "script": {"tmux": {"os": [2, "No such file or directory"]}}},
          {"op": "live_repos", "now": T0 + 62, "script": {"tmux": {"timeout": True}}},
          {"op": "live_repos", "now": T0 + 63, "script": {"tmux": {"out": "tm-z\t/p/z\n"}, "git": {"/p/z": {"out": ""}}}},
          {"op": "live_repos", "now": T0 + 64, "script": {"tmux": {"out": "x\ty\n"}}}]
    return {"name": "live_repos", "steps": st}


def discover_case():
    tree = {"org-a/alpha": "[remote \"origin\"]\n\turl = ssh.github.com:org-a/alpha.git\n",
            "org-c/zeta": "\turl = https://github.com/org-c/zeta\n\tpushurl = https://github.com/org-x/push.git\n",
            "org-c/noconf": None,
            "org-d/other": "url = https://gitlab.com/o/r.git\n",
            "org-e/multi": "[remote \"a\"]\n  url = https://github.com/org-e/one.git\n[remote \"b\"]\n  url=ssh.github.com:org-e/two\n",
            "org-b/beta": "\turl = https://github.com/org-b/beta.git trailing\n"}
    return {"name": "discover_repos", "steps": [{"op": "discover_repos", "tree": tree, "files": ["loose.txt"]},
                                                {"op": "discover_repos", "tree": None, "files": []}]}


def cases():
    return ([rate_cases(), gh_case(), gql_case(), gql_hour_case(), ttl_case(), merge_case(), persist_load_case()]
            + persist_bad_cases()
            + [persist_blocked_case(), fallback_case(), multi_case(), ttl_expiry_case(), backoff_case(), raise_cases(),
               live_case(), discover_case()])


# --- the fakes ---------------------------------------------------------------------------------

class Gh:
    def __init__(self, script):
        self.script = [[parts, list(resps), 0] for parts, resps in script]
        self.calls = []

    def pick(self, argv):
        line = " ".join(argv)
        for entry in self.script:
            if all(p in line for p in entry[0]):
                resps = entry[1]
                r = resps[min(entry[2], len(resps) - 1)]
                entry[2] += 1
                return r
        return {"code": 1, "err": "unscripted call"}


GH = [None]


class FakePopen:
    def __init__(self, cmd, stdin=None, stdout=None, stderr=None, text=None, env=None, start_new_session=None):
        argv = cmd[1:]
        GH[0].calls.append({"argv": argv, "cfg": env["GH_CONFIG_DIR"], "tokens": sorted(k for k in env if k in ("GH_TOKEN", "GITHUB_TOKEN"))})
        self.r = GH[0].pick(argv)
        if "os" in self.r:
            raise FileNotFoundError(*self.r["os"])
        self.pid = -1
        self.returncode = self.r.get("code", 0)
        self.timed = False

    def communicate(self, timeout=None):
        if self.r.get("timeout") and not self.timed:
            self.timed = True
            raise subprocess.TimeoutExpired(["gh"], timeout)
        return self.r.get("out", ""), self.r.get("err", "")


db.subprocess.Popen = FakePopen


def fake_run(script, calls):
    def run(cmd, capture_output=None, text=None, timeout=None):
        calls.append(cmd)
        if cmd[0] == "tmux":
            r = script.get("tmux") or {}
        else:
            r = (script.get("git") or {}).get(cmd[2]) or {"code": 1, "err": "unscripted"}
        if "os" in r:
            raise FileNotFoundError(*r["os"])
        if r.get("timeout"):
            raise subprocess.TimeoutExpired(cmd, timeout)
        return types.SimpleNamespace(returncode=r.get("code", 0), stdout=r.get("out", ""), stderr=r.get("err", ""))
    return run


def reset():
    db._rate["until"] = 0.0
    db._gql["calls"], db._gql["run"] = [], 0
    db._repo_cache.clear()
    db._persist.update(dir=None, loaded=None)
    db._state.update(refreshing=False, done=0, total=0)
    db._errors.clear()
    db._live.update(at=0.0, repos=[])
    db._thread[0] = None


def record(case):
    reset()
    CLOCK[0] = T0
    GH[0] = Gh(case.get("gh") or [])
    cache = tempfile.mkdtemp() if case.get("cache") else None
    path = os.path.join(cache, "build-repos.json") if cache else None
    if case.get("seed") is not None:
        with open(path, "w", encoding="utf-8") as f:
            f.write(case["seed"])
    if case.get("seed_hex"):
        with open(path, "wb") as f:
            f.write(bytes.fromhex(case["seed_hex"]))
    if case.get("block"):
        os.makedirs(path)
    raises = case.get("raise") or {}

    def fetch_one(r):
        if r in raises:
            raise RuntimeError(raises[r])
        return db.fetch_with_prior(r)
    results = []
    for s in case["steps"]:
        n0 = len(GH[0].calls)
        live_calls = []
        op = s["op"]
        if op == "clock":
            CLOCK[0] = s["t"]
            o = None
        elif op == "rate_reset_at":
            try:
                o = db.rate_reset_at(s["err"], s["now"])
            except Exception as e:  # noqa: BLE001
                o = {"raised": repr(e)}
        elif op == "backing_off":
            o = db.backing_off(s["now"])
        elif op == "gql_room":
            o = db.gql_room(s["now"])
        elif op == "gql_spend_n":
            o = [db.gql_spend(s["now"]) for _ in range(s["n"])]
        elif op == "gh_json":
            errs = []
            o = [db.gh_json(s["repo"], s["args"], api=s.get("api", False), errs=errs), errs]
        elif op == "ttl":
            o = db._ttl(s["runs"])
        elif op == "merge_runs":
            o = db.merge_runs(s["old"], s["new"])
        elif op == "fetch_all":
            rows, meta = db.fetch_all(s["repos"], s["now"], fetch_one, wait=s["wait"], cache_dir=cache)
            o = {"rows": [list(r) for r in rows], "meta": meta}
        elif op == "fetch_with_prior":
            o = list(db.fetch_with_prior(s["repo"]))
        elif op == "file":
            o = open(path, encoding="utf-8").read() if os.path.isfile(path) else None
        elif op == "tmp_files":
            o = sorted(n for n in os.listdir(cache) if n.endswith(".tmp"))
        elif op == "live_repos":
            o = db.live_repos(fake_run(s["script"], live_calls), s["now"])
        elif op == "discover_repos":
            root = tempfile.mkdtemp()
            for rel, text in (s["tree"] or {}).items():
                os.makedirs(os.path.join(root, rel))
                if text is not None:
                    os.makedirs(os.path.join(root, rel, ".git"))
                    with open(os.path.join(root, rel, ".git", "config"), "w") as f:
                        f.write(text)
            for name in s["files"]:
                open(os.path.join(root, name), "w").close()
            o = db.discover_repos(root if s["tree"] is not None else os.path.join(root, "missing"))
            shutil.rmtree(root)
        else:
            raise SystemExit("unknown op " + op)
        results.append({"op": op, "out": json.dumps(o), "calls": json.dumps(GH[0].calls[n0:] + live_calls)})
    if cache:
        shutil.rmtree(cache)
    return {"name": case["name"], "results": results}


def main():
    cs = cases()
    with open(os.path.join(HERE, "cases.json"), "w") as f:
        json.dump(cs, f, indent=1)
        f.write("\n")
    with open(os.path.join(HERE, "expected.json"), "w") as f:
        json.dump([record(c) for c in cs], f, indent=1)
        f.write("\n")


main()
