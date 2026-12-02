"""Record the dashboard server goldens from the frozen Python (#12302 W5b).

Usage: python3 -I record.py <architect checkout> <freeze commit>
Writes expected.json beside this file. The frozen `scripts/` tree is extracted with
freeze_source.extract; dashboard-serve.py runs on 127.0.0.1 port 0 only, over a copy of
tree/ in a temp dir. Every view module the server calls (W4b, secrets, chat) is replaced by
a fake that returns a fixed body from views.json or echoes its inputs, the same fakes
tests/dashboard_serve_parity.rs plugs into the Rust seam. dashboard_harness runs for real
over tree/inbox and tree/claude, with its clock fixed at NOW, a fixed tmux session set and
dashboard_archctx.architect_ctx faked. `harness` in the golden holds direct calls of the
harness functions (inputs and outputs), read by src/dashboard/harness/tests.rs. No tmux, gh,
Keychain or tailscale call is made; cancel sends are no-ops.
Normalised in the golden: Date and Server values, the temp tree path, plain or resolved (<ROOT>), a store add's
random id (<ID>), and a gzip body (recorded decompressed, its length as <GZ-LEN>).
The shim's comments drop their Architect task-id prefixes (TASK_ID; Content-Length follows), as
src/dashboard/serve/shim.html does, so no task id is committed.
"""
import copy, difflib, gzip, hashlib, json, os, re, shutil, socket, sys, tempfile, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
os.environ["DASHBOARD_FORMAT"] = "dir"
os.environ["CLAUDE_CONFIG_DIR"] = tempfile.mkdtemp()
import importlib.util  # noqa: E402

spec = importlib.util.spec_from_file_location("dashboard_serve", os.path.join(SRC, "dashboard-serve.py"))
serve = importlib.util.module_from_spec(spec)
spec.loader.exec_module(serve)
ds = serve.ds

V = json.load(open(os.path.join(HERE, "views.json")))
CASES = json.load(open(os.path.join(HERE, "cases.json")))
MTIME = 4070908800
TAILNET = "tail.example.ts.net"
FIXED_TS = "2099-01-01T00:00:00Z"
NOW = MTIME + 60          # the harness clock
TMUX = {"tm-alpha", "tm-gamma"}
TASK_ID = re.compile(r"\bar-[A-Z][0-9A-Za-z]{1,3}: ")  # an Architect task id leading a shim comment


# ---- fakes: the same echo rules as the Rust FakeViews ----
def _pane(session, lines):
    if session == "tm-gone":
        return "not_found", ""
    if session == "tm-down":
        return "unavailable", "tmux not reachable"
    if session == "tm-boom":
        raise RuntimeError("fake pane failure")
    return "ok", {"session": session, "lines": lines, "text": "masked pane text"}


class ProfileError(Exception):
    pass


def _profiles(path, runner=None, refresh=False):
    if refresh:
        raise serve.cli_profiles_mod.ProfileError("profiles file unreadable")
    return {"profiles": [], "refresh": False}


class FakeProjectsView:
    def get(self, ids):
        return {"projects": [], "session_ids": ids}

    def invalidate(self):
        pass


class FakeKeyNames:
    def get(self, refresh=False):
        return {"keys": [], "refresh": refresh}


def _echo(route):
    def handle(handler, parts, *rest):
        return handler._send(200, {"route": route, "method": handler.command, "parts": parts})
    return handle


def _refusal(method, verb, headers, *rest):
    if headers.get("X-Fake-Refuse"):
        return 403, "permission_denied", "CSRF token missing or stale; reload the page"
    return None


def _serve_file(store, item, name):
    store.get("items", item)
    return b"attached bytes\n", "text/plain; charset=utf-8", name.endswith(".txt")


def _upload(store, item, name, rfile, n, sched, il, root, actor="page"):
    data = rfile.read(n)
    return {"item": item, "name": name, "bytes": len(data), "actor": actor}


class FixedTime:
    """dashboard_harness's `time` module: time() is NOW (the server's own clock stays real)."""
    def time(self):
        return float(NOW)


def install_fakes():
    serve.dashboard_il.aggregate = lambda *a, **k: copy.deepcopy(V["il"])
    serve.dashboard_harness.time = FixedTime()
    serve.dashboard_harness.tmux_sessions = lambda run=None: set(TMUX)
    serve.dashboard_harness.dashboard_archctx.architect_ctx = lambda pd, root: copy.deepcopy(V["archctx"])
    serve.dashboard_il.session_views = lambda il, sessions: {"fake_il": sorted(sessions)}
    serve.dashboard_pane.capture = _pane
    serve.cli_profiles_mod.snapshot = _profiles
    serve.dashboard_build.build = lambda now, days, cache_dir=None, context=None: {"view": "build", "days": days}
    serve.build_context.read = lambda *a, **k: None
    serve.dashboard_tasks.stream = lambda store, il, since, now, db=None: {"view": "stream", "since": since}
    serve.dashboard_tasks.build = lambda store, il, cp, inbox, now, days, db=None: {"view": "tasks", "days": days}
    serve.dashboard_viz.cached = lambda *a: {"view": "viz", "days": a[-1]}
    serve.dashboard_viz.with_projects = lambda docs: docs
    serve.DashboardServer.annotate_movement = lambda self, docs: docs
    serve.dashboard_media.brief_rows = lambda store, projects, briefs, denied: copy.deepcopy(V["briefs"])
    serve.dashboard_media.media_rows = lambda store, projects, want, denied, briefs: [{"type": t} for t in sorted(want)]
    serve.dashboard_media.archive_media = lambda store, projects, mid, denied: {"archived": mid}
    serve.dashboard_media.resolve_media = lambda projects, project, segs, denied: (
        os.path.join(projects[project], *segs) if project == "architect" and segs == ["media", "x.svg"] else None)
    serve.share_sync = None
    serve.dashboard_attach.serve_file = _serve_file
    serve.dashboard_attach.handle_upload = _upload
    serve.dashboard_attach.max_bytes = lambda: 64
    serve.dashboard_updates.check_item = lambda root, item, inbox, timeout=4.0: {"added": 1, "pending": 0, "errors": []}
    serve.dashboard_secrets.handle = _echo("secrets")
    serve.dashboard_lifecycle.handle = _echo("lifecycle")
    serve.dashboard_add.handle = _echo("add")
    serve.dashboard_remind.handle = _echo("remind")
    serve.dashboard_share.handle = _echo("share")
    serve.dashboard_alerts.handle = lambda handler, parts, q: handler._send(200, {"route": "alerts", "since": (q.get("since") or [""])[0]})
    serve.dashboard_cancel.dsec.refusal = _refusal
    serve.brief_views.mark_for_you = lambda rows, items, pins: None   # part of the seam's brief_rows


# ---- the tree ----
SEED = {
    "meta": {"state": {"owner_name": "Owner"}},
    "accounts": {"acct-a": {"account": "acct-a"}, "nobody-label": {}},
    "sessions": {"S01": {"name": "tm-alpha", "project": "architect"}, "S02": {"name": "tm-beta"}, "S03": {"note": "no name"}},
    "items": {
        "D01": {"title": "Pick a fixture name", "status": "open"},
        "D02": {"title": "Answered and relayed", "status": "answered", "relayed": True},
        "D03": {"title": "Answered not relayed", "status": "answered", "answer_note": "pending"},
        "T02": {"title": "Fixture task", "status": "open", "kind": "task"},
        "A05": {"title": "Closed blocker", "status": "done", "starred": True},
        "B06": {"title": "Blocker by B", "status": "open"},
        "Q07": {"title": "Selftest canary row", "status": "open"},
        "R12": {"title": "Legacy R", "status": "wont_do"},
        "X08": {"title": "Feedback to task", "status": "open", "feedback": {"status": "new", "to": "task"}},
    },
}


def seed_fixture():
    """Write tree/store from SEED once (committed; the Rust test copies it as is)."""
    root = os.path.join(HERE, "tree", "store")
    if os.path.isdir(root):
        return
    store = ds.Store(root, fmt="dir", clock=lambda: FIXED_TS)
    for coll, docs in SEED.items():
        for i, d in docs.items():
            store.set(coll, i, d, actor="seed")
    os.unlink(os.path.join(root, ".lock"))


def make_tree():
    root = tempfile.mkdtemp()
    tree = os.path.join(root, "tree")
    shutil.copytree(os.path.join(HERE, "tree"), tree)
    for dp, dirs, files in os.walk(tree):
        for n in files + dirs:
            os.utime(os.path.join(dp, n), ns=(MTIME * 10**9, MTIME * 10**9))
    return tree


def start(kind):
    tree = make_tree()
    store = ds.Store(os.path.join(tree, "store"), fmt="dir", clock=lambda: FIXED_TS)
    tpl = os.path.join(tree, "templates", "dashboard")
    if kind == "session":
        config = serve.session_config("Fixture IL", "https://example.invalid/briefs/", "tm-alpha")
        projects = {}
    else:
        config = dict(serve.ARCHITECT_CONFIG, briefs_abs=os.path.join(tree, "local", "briefs") + "/")
        projects = {"architect": tree}
    page = os.path.join(tpl, "missing.html" if kind == "broken" else "index.html")
    srv = serve.DashboardServer(
        0, store, page=page, briefs=os.path.join(tree, "local", "briefs"), tailnet_names=(TAILNET,),
        projects=projects, vendor=os.path.join(tpl, "vendor"), ledger=os.path.join(tree, "local", "usage", "ledger.jsonl"),
        config=config, nav_file=os.path.join(tree, "local", "il-dashboards.json"),
        il_schedule=os.path.join(tree, "local", "il-schedule.json"), architect_il=os.path.join(tree, "local", "il"),
        tokens=os.path.join(tree, "local", "usage", "token-hourly.jsonl"), live_page=os.path.join(tpl, "live.html"),
        inbox=os.path.join(tree, "inbox"), claude_projects=os.path.join(tree, "claude"),
        keymeta=os.path.join(tree, "local", "keymeta.json"), static=tpl, projects_view=FakeProjectsView(),
        lifecycle=object(), cli_profiles=os.path.join(tree, "local", "cli-profiles.json"), key_names=FakeKeyNames())
    srv.build_lookup = lambda: copy.deepcopy(V["build_items"])
    srv.cancel_run = lambda repo, rid: (rid != "13", "cancel requested" if rid != "13" else "fake gh failure")
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, tree


def request(port, case, etags, tree):
    plan_sha = hashlib.sha256(open(os.path.join(tree, "notes", "plan.md"), "rb").read()).hexdigest()

    def fill(s):
        s = s.replace("{host}", f"127.0.0.1:{port}").replace("{port}", str(port)).replace("{plan_sha}", plan_sha)
        return re.sub(r"\{etag:([a-z0-9-]+)\}", lambda m: etags[m.group(1)], s)
    headers = [(k, fill(v)) for k, v in case["headers"]]
    body = fill(case["body"]).encode() if "body" in case else case.get("raw_body", "").encode()
    if "body" in case and not any(k == "Content-Length" for k, _ in headers):
        headers.append(("Content-Length", str(len(body))))
    raw = f"{case['method']} {fill(case['path'])} HTTP/1.0\r\n".encode()
    raw += b"".join(f"{k}: {v}\r\n".encode() for k, v in headers) + b"\r\n" + body
    s = socket.create_connection(("127.0.0.1", port), timeout=10)
    s.sendall(raw)
    data = b""
    while True:
        chunk = s.recv(65536)
        if not chunk:
            break
        data += chunk
        if case.get("sse") and b": open\n\n" in data:
            break
    s.close()
    return data


def parse(data, tree):
    head, _, body = data.partition(b"\r\n\r\n")
    lines = head.decode("latin-1").split("\r\n")
    hdrs = []
    for ln in lines[1:]:
        k, _, v = ln.partition(": ")
        hdrs.append([k, v])
    gz = any(k == "Content-Encoding" and v == "gzip" for k, v in hdrs)
    if gz:
        body = gzip.decompress(body)
    raw = body.decode("utf-8")
    scrubbed = TASK_ID.sub("", raw)
    norm = []
    for k, v in hdrs:
        if k == "Content-Length" and not gz and scrubbed != raw:
            v = str(len(scrubbed.encode("utf-8")))
        if k in ("Date", "Server"):
            v = f"<{k.upper()}>"
        elif k == "Content-Length" and gz:
            v = "<GZ-LEN>"
        norm.append([k, v.replace(os.path.realpath(tree), "<ROOT>").replace(tree, "<ROOT>")])
    text = scrubbed.replace(os.path.realpath(tree), "<ROOT>").replace(tree, "<ROOT>")
    text = re.sub(r'"id": "[0-9a-f]{12}4[0-9a-f]{3}[89ab][0-9a-f]{3}"', '"id": "<ID>"', text)
    return {"status_line": lines[0], "headers": norm, "gzip": gz, "body": text}


# ---- direct harness calls (#12302 W5b sub-slice 2) ----
H_INPUTS = {
    "sessions": [
        {"name": "tm-alpha", "project": "fixture", "goal": "G01 · Ship the fixture", "summary": "Working on   the parser", "state": "working"},
        {"name": "tm-beta", "state": "parked", "updated": "2099-01-01T00:00:00Z"},
        {"name": "tm-gamma", "goal": "G02", "state": "refreshing"},
        {"name": "tm-gone", "updated": "2098-12-31T12:00:00Z", "state": "working"},
        {"name": "tm-old", "updated": "2098-01-01T00:00:00Z"},
        "not a dict", {"note": "no name"}],
    "items": [
        {"kind": "task", "session": "tm-alpha", "status": "open", "id": "T1", "title": "Open   task"},
        {"kind": "task", "session": "tm-alpha", "status": "done", "id": "T2", "title": "Done task"},
        {"kind": "task", "session": "tm-alpha", "status": "open", "blocks_session": True, "title": "Blocked task"},
        {"kind": "task", "session": "tm-alpha", "status": "wont_do", "id": "T4"},
        {"status": "open", "blocks_session": True, "session": "tm-gamma"},
        {"kind": "decision", "session": "tm-alpha", "status": "open"}],
    "goals": [
        {"kind": "factory", "sessions": ["tm-gamma"], "lifecycle": "active"},
        {"kind": "factory", "sessions": ["tm-beta"], "lifecycle": "done"},
        {"kind": "goal", "sessions": ["tm-alpha"]}],
    "project_cwds": {"tm-alpha": "/fixture/alpha-proj", "tm-beta": "/fixture/beta-proj"},
    "roots": {"fixture": "/fixture", "architect": "/fixture/arch"},
    "tmux": ["tm-alpha", "tm-architect-poll", "tm-gamma", "tm-zeta"],
    "session_status": [[d, a, r, g] for d in (None, "parked", "refreshing", "working", "idle") for a in (True, False)
                       for r in (None, "working", "exited", "idle") for g in (False, True)],
    "map_state": [
        [None, None, None, True, [], False], [None, None, None, False, ["ok"], False], [None, None, None, False, ["slow", "done"], False],
        [None, None, None, False, ["park"], False], [None, None, None, False, [], True], ["working", 0, 19999, False, [], False],
        ["working", 0, 20000, False, [], False], ["working", 0, None, False, [], False], ["idle", 15, None, False, [], False],
        ["idle", 16, None, False, [], False], ["idle", 16, None, False, [], True], ["idle", None, None, False, [], False],
        ["idle", 0, 5, False, [], False], ["idle", 99.5, 5, False, [], False], ["working", 0, 19999.5, False, [], False]],
    "architect_state": [[0, 0, None], [NOW - 600, 0, None], [NOW - 601, 0, "sleeping"], [0, NOW - 10, "sleeping"], [0, 0, "awake"]],
    "one_line": [["  two   words  ", 160], ["x" * 20, 10], ["x" * 10, 10], [None, 160], [0, 160], [[1, 2], 160], [{"a": 1}, 160],
                 [3.5, 160], [True, 160], ["token: abc and Secret=def", 160], ["\u017fecret=x", 160], ["api_\u212aey = v1", 160],
                 ["apikey:v", 160], ["api-key:", 160], ["password  =  p w", 160], ["passwd=1 bearer=2", 160],
                 ["Bearer\tabc", 160], ["secretkey=1", 160], ["\u0130token=x", 160], ["tab\tand\u00a0nbsp", 160],
                 ["token=" + "y" * 200, 40]],
    "scrub": ["ghp_abcdefghijkl", "xghp_abcdefghijklmnop", "AKIAABCDEFGHIJKL", "akiaabcdefghijklm", "sk-short",
              "\u017fk-abcdefghijklmn", "github_pat_ABCDEFGHIJKL_more", "a sk-abcdefghijklmnop.b", None, 5, "",
              "line one token=a\nsecret: b\n\npasswd = c d", "\u00e9ghp_abcdefghijklmn", "x" * 20010],
    "denied": ["/a/b/.env", "/a/Secret.md", "/a/node_modules/x.md", "/a/target/x", "/a/.git/config", "/a/id_rsa.pub",
               "/a/cert.PEM", "/a/ok.md", "/a/key.p12", "/a/b.pfx", "/a/my.envelope", "/a/b/credentials.json", "/targets/x.md"],
    "resolve": [["gamma", ["tm-alpha", "tm-gamma"]], ["tm-alpha", ["tm-alpha"]], ["alpha", ["tm-alpha-2"]],
                ["alpha-2", ["alpha-2-9"]], ["x", []], ["tm-x", ["tm-x-01"]]],
    "unified_diff": [
        ["", "a\nb\n"], ["a\nb\nc\n", ""], ["same\n", "same\n"], ["", ""],
        ["\n".join("l%d" % i for i in range(20)), "\n".join(("L%d" % i if i in (3, 15) else "l%d" % i) for i in range(20))],
        ["a\nb\nc\nd\ne", "a\nB\nc\nd\nE\nf"], ["x\r\ny\u2028z", "x\ny\nz"],
        ["\n".join(["}"] * 5 + ["x"]), "\n".join(("}" if i % 2 else "line %d" % i) for i in range(250))]],
    "titles": ["titles/titled.md", "titles/no-title_file.v2.md", "titles/blob.bin", "titles/missing-file.md", "titles/..hidden"],
    "locs": ["titles/titled.md", "titles/no-title_file.v2.md", "titles/blob.bin", "titles/empty.txt", "titles/missing.txt", "titles"],
    "tmux_runs": [[0, "tm-a\n tm-b \n\n", ""], [1, "", "no server running on /tmp/x"], [1, "", "error connecting"], None],
}


class _Run:
    def __init__(self, spec):
        self.spec = spec

    def __call__(self, *a, **k):
        if self.spec is None:
            raise OSError("tmux not found")
        code, out, err = self.spec
        return type("R", (), {"returncode": code, "stdout": out, "stderr": err})()


def record_harness():
    """Direct calls of the frozen dashboard_harness over a temp copy of tree/; {inputs, now, cases}."""
    H, I = serve.dashboard_harness, json.loads(json.dumps(H_INPUTS))
    tree = make_tree()
    inbox, claude = os.path.join(tree, "inbox"), os.path.join(tree, "claude")
    real_ctx = H.dashboard_archctx.architect_ctx
    H.dashboard_archctx.architect_ctx = lambda pd, root: dict(V["archctx"], root=root)
    out = {}

    def run(now, fast=False, tmux=True, user_state="sleeping"):
        return H.build(inbox, claude, I["sessions"], I["items"], now=now, project_cwds=I["project_cwds"], roots=I["roots"],
                       goal_docs=I["goals"], user_state=user_state, tmux=set(I["tmux"]) if tmux else None, fast=fast)
    out["build"] = run(NOW)
    out["build_fast"] = run(NOW, fast=True, tmux=False, user_state=None)
    for d in out["build"]["docs"]:
        out["diff:" + d["id"]] = H.doc_diff(d["id"])
    out["diff:unknown"] = H.doc_diff("000000000000")
    out["build_later"] = run(NOW + 2 * 3600)
    live = H.read_json(os.path.join(inbox, "dashboard-live.json"))
    out["fleet"] = H.fleet_status(I["sessions"], I["goals"], set(I["tmux"]), live, now=NOW)
    out["fleet_no_tmux"] = H.fleet_status(I["sessions"], I["goals"], None, live, now=NOW)
    out["fleet_no_live"] = H.fleet_status(I["sessions"], I["goals"], None, None, now=NOW)
    out["session_status"] = [H.session_status(*c) for c in I["session_status"]]
    out["map_state"] = [H.map_state(r, i, t, b, [{"state": a} for a in ag], messaged=m) for r, i, t, b, ag, m in I["map_state"]]
    out["architect_state"] = [H.architect_state(w, m, u, NOW) for w, m, u in I["architect_state"]]
    out["one_line"] = [H.one_line(t, n) for t, n in I["one_line"]]
    out["scrub"] = [H._scrub(t) for t in I["scrub"]]
    out["denied"] = [H._doc_denied(p) for p in I["denied"]]
    out["resolve"] = [H.resolve_target(t, n) for t, n in I["resolve"]]
    out["unified_diff"] = ["\n".join(difflib.unified_diff(a.splitlines(), b.splitlines(), "before", "after", lineterm="", n=2))
                           for a, b in I["unified_diff"]]
    out["titles"] = [H.doc_title(os.path.join(tree, r)) for r in I["titles"]]
    out["locs"] = [H.file_loc(os.path.join(tree, r)) for r in I["locs"]]
    out["tmux_runs"] = [(sorted(x) if x is not None else None) for x in (H.tmux_sessions(_Run(sp)) for sp in I["tmux_runs"])]
    H.dashboard_archctx.architect_ctx = real_ctx
    shutil.rmtree(os.path.dirname(tree))
    return {"now": NOW, "inputs": I, "cases": {k: json.dumps(v) for k, v in out.items()}}


def main():
    seed_fixture()
    harness = record_harness()   # before the fakes: the real tmux_sessions over a fake runner
    install_fakes()
    H = serve.dashboard_harness   # the server starts with fresh harness state, as the Rust server does
    H._doc_state, H._agent_cache, H._title_cache, H._loc_cache = {"off": {}, "changes": [], "sends": []}, {}, {}, {}
    servers = {k: start(k) for k in ("architect", "session", "broken")}
    # brief_views.archive_root(): the architect server's tree/archive (moved briefs keep their old path)
    os.environ["ARCHITECT_BRIEFS_ARCHIVE"] = os.path.join(servers["architect"][1], "archive")
    out, etags = [], {}
    for case in CASES:
        srv, tree = servers[case.get("server", "architect")]
        got = parse(request(srv.server_address[1], case, etags, tree), tree)
        for k, v in got["headers"]:
            if k == "ETag":
                etags[case["name"]] = v
        out.append(dict(name=case["name"], **got))
        time.sleep(0.01)
    golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["dashboard-serve.py"], SRC),
              "view_bodies": {k: json.dumps(v) for k, v in V.items()}, "cases": out, "harness": harness}
    with open(os.path.join(HERE, "expected.json"), "w") as f:
        json.dump(golden, f, indent=1)
        f.write("\n")
    for srv, _ in servers.values():
        srv.shutdown()
        srv.server_close()


main()
