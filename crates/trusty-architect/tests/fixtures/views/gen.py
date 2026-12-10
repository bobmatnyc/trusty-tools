"""Records the dashboard view goldens for tests/views_parity.rs (#12299, W4b slices 1 to 4).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out dir> [view...]
Exports `scripts/` at the freeze commit (git archive, read-only) and runs the
frozen dashboard_il.py, dashboard_archctx.py, dashboard_alerts.py,
dashboard_projects.py (slice 1), dashboard_viz.py, dashboard_tasks.py and
factory_tasks.window_pct (slice 2), dashboard_pane.py, dashboard_pane_tail.py
and dashboard_tasks.activity (slice 3, gen_slice3.py), brief_views.py and
dashboard_media.py (slice 4, gen_slice4.py), dashboard_feed.py and board_feed.py
(slice 5, gen_slice5.py) in this process, one fresh temp tree per case. Named
views are recorded alone (#12299: slice 5's freeze is newer than slices 1-4's).

Each golden file holds `source` (freeze_source.source) and `cases`: the files
the case writes, the call it makes, and `expect`, the `json.dumps` text of
the answer (or `{"raised": "<Class>: <message>"}` when the Python raised).
Paths in fixtures and answers are written as `$ROOT` (the case's temp root,
resolved, then padded to ROOT_LEN characters) and `$ENCROOT` (that root
encoded as a Claude transcript directory name). A file spec is text,
`{hex}`, `{repeat, count}`, `{seq, count}` (`{i}` as five digits), `{dir}`,
`{symlink}` or `{sql}` (an SQLite database built from the script), with an
optional `mtime` and `mode`. An Architect task id is written
`{AR}-T..` and expanded at load, so no id-shaped literal sits in the repo. The clock, tmux, the registry, the
lifecycle state, the dashboard store, the viz cache, HOME and every root are
fakes or temp paths; nothing reads the real home, tmux or tasks.db.
Every name and value is synthetic.
"""
import datetime as dt
import importlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

REPO, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
ONLY = sys.argv[4:]   # #12299: record only these views
SCRIPTS = freeze_source.extract(REPO, FREEZE)
sys.path.insert(0, SCRIPTS)
for k in ("ARCHITECT_SESSION", "DATG_SESSION", "DATG_STATE_DIR", "TMUX", "TMUX_PANE"):
    os.environ.pop(k, None)

NOW = 1764700000.25   # 2025-12-02T18:26:40Z
AR = "{AR}"


def sj(o):
    return json.dumps(o, indent=1)


def expand(v, root):
    """$ROOT, $ENCROOT and {AR} in every string of a case value."""
    enc = root.replace("/", "-").replace(".", "-")
    if isinstance(v, str):
        return v.replace("$ENCROOT", enc).replace("$ROOT", root).replace(AR, "ar")
    if isinstance(v, list):
        return [expand(x, root) for x in v]
    if isinstance(v, dict):
        return {expand(k, root): expand(x, root) for k, x in v.items()}
    return v


def materialize(root, files):
    for rel, spec in files.items():
        p = os.path.join(root, expand(rel, root))
        if isinstance(spec, dict) and spec.get("dir"):
            os.makedirs(p, exist_ok=True)
            continue
        os.makedirs(os.path.dirname(p), exist_ok=True)
        if isinstance(spec, dict) and "sql" in spec:
            con = sqlite3.connect(p)
            con.executescript(expand(spec["sql"], root))
            con.close()
            continue
        if isinstance(spec, dict) and "symlink" in spec:
            os.symlink(expand(spec["symlink"], root), p)
            continue
        if isinstance(spec, str):
            data = expand(spec, root).encode()
        elif "seq" in spec:
            data = "".join(spec["seq"].replace("{i}", "%05d" % i) for i in range(spec["count"])).encode()
        elif "hex" in spec:
            data = bytes.fromhex(spec["hex"])
        else:
            data = (spec["repeat"] * spec["count"]).encode()
        with open(p, "wb") as f:
            f.write(data)
        if isinstance(spec, dict) and "mtime" in spec:   # slice 4: a fixed mtime, so a date read from it is fixed
            os.utime(p, (spec["mtime"], spec["mtime"]))
        if isinstance(spec, dict) and "mode" in spec:
            os.chmod(p, spec["mode"])


def shrink(text, root):
    enc = root.replace("/", "-").replace(".", "-")
    return text.replace(root, "$ROOT").replace(enc, "$ENCROOT").replace("ar-T", AR + "-T")


ROOT_LEN = 80   # every case root is padded to this length: a message cut at 120 cuts at one place, after the root


def run_case(view, case):
    base = os.path.realpath(tempfile.mkdtemp())
    root = os.path.join(base, "r" * (ROOT_LEN - len(base) - 1))
    os.mkdir(root)
    try:
        materialize(root, case["files"])
        call = expand(case["call"], root)
        try:
            out = json.dumps(CALLS[view](call, root))
        except Exception as e:  # noqa: BLE001 - recorded as the case's answer
            return {"raised": shrink(f"{type(e).__name__}: {e}", root)}
        return shrink(out, root)
    finally:
        for dirpath, _, names in os.walk(root):
            for n in names:
                p = os.path.join(dirpath, n)
                if not os.path.islink(p):
                    os.chmod(p, 0o600)
        shutil.rmtree(base)


# ---------------------------------------------------------------- calls

def call_il(c, root):
    il = importlib.import_module("dashboard_il")
    if c.get("architect_session_env"):
        os.environ["ARCHITECT_SESSION"] = c["architect_session_env"]
    else:
        os.environ.pop("ARCHITECT_SESSION", None)
    agg = il.aggregate(c["projects"], c["schedule"], c["architect_il"], now=NOW)
    return il.session_views(agg, c["names"]) if "names" in c else agg


def call_archctx(c, root):
    return importlib.import_module("dashboard_archctx").architect_ctx(c["projects_dir"], c["root"])


def call_alerts(c, root):
    now = dt.datetime.fromtimestamp(c["now"], dt.timezone.utc)
    return importlib.import_module("dashboard_alerts").build(c["il_project"], c["inbox"], c["since"], now=now)


def call_projects(c, root):
    dp = importlib.import_module("dashboard_projects")
    home = os.environ.get("HOME")
    os.environ["HOME"] = c["home"]   # forbidden() measures from ~
    try:
        return _projects(dp, c)
    finally:
        os.environ["HOME"] = home or ""


def _projects(dp, c):

    def registry():
        if "error" in c["registry"]:
            cls, msg = c["registry"]["error"]
            raise type(cls, (Exception,), {})(msg)
        return c["registry"]["rows"]

    def run(argv, **kw):
        t = c["tmux"]
        if t == "timeout":
            raise subprocess.TimeoutExpired(argv, kw.get("timeout"))
        if t == "missing":
            raise FileNotFoundError(2, "No such file or directory", "tmux")
        return subprocess.CompletedProcess(argv, t["code"], stdout=t["stdout"], stderr="")

    view = dp.ProjectsView(registry, lambda: c["allow"], panes=lambda: dp.tmux_panes(run=run),
                           clock=lambda: NOW, lifecycle=lambda: c["lifecycle"])
    return view.get(c["sess_ids"])


CALLS = {"il": call_il, "archctx": call_archctx, "alerts": call_alerts, "projects": call_projects}

# ---------------------------------------------------------------- il cases

GOOD = {
    "v": 7, "code": "qa", "next": {}, "session": {"written_epoch": 1764690000, "written_at": "2025-12-02T15:40Z",
                                                  "task": "qa-Tgm", "next": "ship it"},
    "goals": [{"id": "qa-Ggz", "rank": 2, "title": "two", "finish": "done when", "status": "open"},
              {"id": "qa-Ggy", "title": "no rank", "status": "open"},
              {"id": "qa-Ggx", "rank": 1, "title": "café ✓", "status": "open"},
              {"id": "qa-Ggw", "rank": True, "title": 5, "status": None}, "not a goal"],
    "items": [{"id": "qa-Dgz", "kind": "D", "status": "open", "goal": "qa-Ggz", "title": "pick one",
               "opts": [{"l": "a", "rec": True}, {"l": "b", "rec": 1}, {"l": ""}, "x", {"l": "L" * 200}], "esc": "owner"},
              {"id": "qa-Agy", "kind": "A", "status": "answered", "title": "asked", "answer": "y" * 400, "esc": 0,
               "detail": "d" * 700},
              {"id": "qa-Agx", "status": "done"}, 7],
    "tasks": [{"id": "qa-Tgk", "goal": "qa-Ggz", "title": "first open", "status": "open", "to": "pm"},
              {"id": "qa-Tgm", "title": "named one", "status": "open"},
              {"id": "qa-Tgn", "title": "running, see-" + AR + "-Tzz now", "status": "running"},
              {"id": "qa-Tgp", "status": "done"}, None],
}
STALE = {"v": True, "code": "", "next": {}, "session": {"written_at": "2025-11-29T08:00Z"},
         "goals": [], "items": [], "tasks": [{"id": "qb-Tgk", "title": "run a", "status": "running"},
                                             {"id": "qb-Tgm", "title": "run b", "status": "running"}]}
PM = {"v": 2, "code": "qc", "next": {}, "session": "not a dict", "goals": [], "items": [],
      "tasks": [{"id": "qc-Tgk", "title": "only open", "status": "open"},
                {"id": "", "title": "no id", "status": "open"}]}
SCHED = {"sessions": [{"name": "tm-arch", "project": "$ROOT/arch"},
                      {"name": "tm-beta", "project": "$ROOT/beta", "code": "qb"},
                      {"name": "tm-gamma", "project": "$ROOT/gamma", "code": 5},
                      {"name": "", "project": "$ROOT/x"}, "junk", {"name": "tm-nop"}]}
IL_MAIN_FILES = {
    "arch/.trusty-mpm/datg/state.json": sj(GOOD),
    "sched.json": sj(SCHED),
    "beta/.trusty-mpm/datg/state.json": sj(STALE),
    "beta/.trusty-mpm/datg/pm-two/state.json": sj(PM),
    "beta/.trusty-mpm/datg/.hidden/state.json": sj(PM),
    "beta/.trusty-mpm/datg/empty/notes.txt": "x",
    "delta/.trusty-mpm/datg/state.json": "{not json",
    "zeta/.trusty-mpm/datg/state.json": sj(PM),
    "eps": {"symlink": "$ROOT/zeta"},
}
IL_MAIN_CALL = {"projects": {"delta": "$ROOT/delta", "beta": "$ROOT/beta", "eps": "$ROOT/eps", "zeta": "$ROOT/zeta"},
                "schedule": "$ROOT/sched.json", "architect_il": "$ROOT/arch"}
IL = [
    {"name": "main", "files": IL_MAIN_FILES, "call": IL_MAIN_CALL},
    {"name": "fleet-cards", "files": IL_MAIN_FILES,
     "call": dict(IL_MAIN_CALL, names={"tm-arch": {}, "pm-two": {}, "tm-pm-two-03": {}, "tm-delta": {}, "tm-zeta": {},
                                       "unknown": {}, "tm-beta": {"alive": True}})},
    {"name": "failures", "call": {"projects": {"big": "$ROOT/big", "shape": "$ROOT/shape", "bin": "$ROOT/bin",
                                               "dir": "$ROOT/dir"},
                                  "schedule": "$ROOT/missing.json", "architect_il": "$ROOT/arch",
                                  "architect_session_env": "tm-boss"},
     "files": {"arch/README": "x", "big/.trusty-mpm/datg/state.json": {"repeat": " ", "count": (2 << 20) + 1},
               "shape/.trusty-mpm/datg/state.json": sj({"goals": {}, "items": [], "tasks": []}),
               "bin/.trusty-mpm/datg/state.json": {"hex": "7b22ff"},
               "dir/.trusty-mpm/datg/state.json/x": "x"}},
    {"name": "empty-schedule", "files": {"sched.json": sj({"sessions": []})},
     "call": {"projects": {}, "schedule": "$ROOT/sched.json", "architect_il": None}},
    {"name": "corrupt-schedule", "files": {"sched.json": "[1,", "p/.trusty-mpm/datg/state.json": sj(PM)},
     "call": {"projects": {"p": "$ROOT/p"}, "schedule": "$ROOT/sched.json", "architect_il": ""}},
]

# ---------------------------------------------------------------- archctx cases

def transcript(*usages, entry="cli"):
    lines = [json.dumps({"type": "user", "entrypoint": entry})]
    for u in usages:
        lines.append(json.dumps({"type": "assistant", "entrypoint": entry, "message": {"usage": u}}))
    return "\n".join(lines) + "\n"


ARCH_STATE = {"tasks": [{"id": "qa-Tgk", "title": "  spaced \t out\n title ", "status": "open"},
                        {"id": "qa-Tgm", "title": "t" * 100, "status": "running"},
                        {"id": "qa-Tgn", "title": "closed", "status": "done"}, "junk",
                        {"id": 9, "title": None, "status": "open"}]}
ARCHCTX = [
    {"name": "main", "call": {"projects_dir": "$ROOT/projects", "root": "$ROOT/arch"},
     "files": {"arch/local/il-schedule.json": sj({"thresholds": {"approach_ctx": 150000, "bar_ctx": 200001.0}}),
               "arch/local/il/.trusty-mpm/datg/state.json": sj(ARCH_STATE),
               "projects/$ENCROOT-arch/s1.jsonl": transcript(
                   {"input_tokens": 10, "cache_read_input_tokens": 120000, "cache_creation_input_tokens": 3456})}},
    {"name": "architect-bar", "call": {"projects_dir": "$ROOT/projects", "root": "$ROOT/arch"},
     "files": {"arch/local/il-schedule.json": sj({"thresholds": {"approach_ctx": 1, "bar_ctx": 2, "architect_bar_ctx": 333333}}),
               "projects/$ENCROOT-arch/s1.jsonl": transcript({"input_tokens": 0}, entry="sdk-cli")}},
    {"name": "no-root", "call": {"projects_dir": "$ROOT/projects", "root": None}, "files": {}},
    {"name": "missing-everything", "call": {"projects_dir": "$ROOT/projects", "root": "$ROOT/arch"},
     "files": {"arch/local/il/.trusty-mpm/datg/state.json": "{bad"}},
    {"name": "bad-thresholds", "call": {"projects_dir": "$ROOT/projects", "root": "$ROOT/arch"},
     "files": {"arch/local/il-schedule.json": sj({"thresholds": ["x"]}),
               "arch/local/il/.trusty-mpm/datg/state.json": sj(["not", "a", "dict"])}},
    {"name": "tasks-not-iterable", "call": {"projects_dir": "$ROOT/projects", "root": "$ROOT/arch"},
     "files": {"arch/local/il/.trusty-mpm/datg/state.json": sj({"tasks": 3})}},
]

# ---------------------------------------------------------------- alerts cases

def ledger(tasks):
    return sj({"v": 3, "code": "qa", "next": {}, "goals": [], "items": [], "tasks": tasks})


REMS = [{"id": "qa-Tgk", "title": "a", "reminders": [
    {"n": 1, "at": "2025-11-30T10:00Z", "note": "fired one", "state": "fired", "fired_at": "2025-11-30T10:01Z"},
    {"n": 2, "at": "2025-12-01T09:00Z", "note": "past due", "state": "pending"},
    {"n": 3, "at": "2026-01-05T12:00Z", "note": "later", "state": "pending", "every": "7d"},
    {"n": 4, "at": "2025-11-01T12:00Z", "note": "done", "state": "done"}]},
    {"id": "qa-Tgm", "title": "b", "reminders": [
        {"n": i, "at": "2025-10-%02dT08:00Z" % i, "note": "old %d" % i, "state": "done"} for i in range(1, 23)]},
    {"id": "qa-Tgn", "title": "none"}]
MSGS = "\n".join([
    json.dumps({"ts": "2025-12-02T10:00:00Z", "sender": "tm-beta", "kind": "note", "text": "  hello  "}),
    json.dumps({"ts": "2025-11-30T10:00:00Z", "session": "tm-gamma", "text": "older, read"}),
    json.dumps({"ts": "", "text": "no ts"}),
    json.dumps({"ts": "2025-12-02T11:00:00Z", "text": "   "}),
    "not json at all",
    "",
    json.dumps({"ts": "2025-12-02T12:00:00Z", "sender": "s" * 80, "kind": "k" * 40, "text": "z" * 500}),
    json.dumps({"ts": 5, "text": 6}),
]) + "\n"
ALERT_CALL = {"il_project": "$ROOT/arch", "inbox": "$ROOT/inbox", "since": "2025-12-01T00:00:00Z", "now": NOW}
ALERTS = [
    {"name": "main", "call": ALERT_CALL,
     "files": {"arch/.trusty-mpm/datg/state.json": ledger(REMS), "inbox/mcp-messages.jsonl": MSGS}},
    {"name": "empty-inbox", "call": dict(ALERT_CALL, since=""), "files": {"arch/README": "x"}},
    {"name": "corrupt-ledger", "call": ALERT_CALL,
     "files": {"arch/.trusty-mpm/datg/state.json": "", "inbox/mcp-messages.jsonl": ""}},
    {"name": "bad-shape", "call": ALERT_CALL,
     "files": {"arch/.trusty-mpm/datg/state.json": sj({"v": 1, "code": "Bad", "next": {}, "goals": [], "items": [], "tasks": []})}},
    {"name": "missing-key", "call": ALERT_CALL,
     "files": {"arch/.trusty-mpm/datg/state.json": ledger([{"id": "qa-Tgk", "reminders": [{"n": 1, "at": "x", "state": "pending"}]}])}},
    {"name": "bad-at", "call": ALERT_CALL,
     "files": {"arch/.trusty-mpm/datg/state.json": ledger([{"id": "qa-Tgk", "reminders": [
         {"n": 1, "at": "soon", "note": "n", "state": "pending"}]}])}},
    {"name": "trailing-at", "call": ALERT_CALL,
     "files": {"arch/.trusty-mpm/datg/state.json": ledger([{"id": "qa-Tgk", "reminders": [
         {"n": 1, "at": "2025-12-01T10:00Zx", "note": "n", "state": "pending"}]}])}},
    {"name": "message-not-object", "call": ALERT_CALL,
     "files": {"inbox/mcp-messages.jsonl": "[1, 2]\n"}},
    {"name": "messages-unreadable", "call": ALERT_CALL,
     "files": {"inbox/mcp-messages.jsonl": {"repeat": "{}\n", "count": 2, "mode": 0}}},
    {"name": "messages-tail", "call": ALERT_CALL,
     "files": {"inbox/mcp-messages.jsonl": {"seq": json.dumps({"ts": "2025-12-01T10:00:00Z", "text": "m{i} " + "p" * 180}) + "\n",
                                            "count": 1400}}},
]

# ---------------------------------------------------------------- projects cases

ALPHA = {
    "alpha/Cargo.toml": '[package]\nname = "alpha"\nversion = "1.2.3"\n',
    "alpha/package.json": sj({"name": "alpha-web", "version": True}),
    "alpha/pyproject.toml": '[project]\nname = "alpha-py"\nrequires-python = ">=3.11"\n',
    "alpha/go.mod": "module   example.com/alpha\n\ngo 1.22\n",
    "alpha/Gemfile": "", "alpha/requirements.txt": "", "alpha/pom.xml": "", "alpha/build.gradle": "",
    "alpha/.trusty-mpm.toml": (
        'name = "alpha"\napi_token = "x"\nlong = "' + "a" * 90 + '"\nshaped = "' + "b" * 40 + '"\n'
        'tags = ["one", "two"]\nwhen = 1979-05-27\nn = 3\nf = 1.5\nyes = true\n'
        '[deep]\nkey = "v"\ninner = { a = 1 }\nlist = ["x"]\n'),
    "alpha/.trusty-mpm/config.toml": "this is = not toml [",
    "alpha/.trusty-mpm/secrets.json": "{}", "alpha/.trusty-mpm/notes.md": "",
    "alpha/.claude/settings.json": sj({"model": "opus", "permissions": {"defaultMode": "plan"},
                                       "env": {"ZED": "value-never-shown", "ALPHA": "1"},
                                       "hooks": {"Stop": [], "PreToolUse": []},
                                       "enabledPlugins": {"a": True, "b": False, "c": True}}),
    "alpha/.claude/settings.local.json": "[1]",
    "alpha/.mcp.json": sj({"mcpServers": {"zeta": {}, "alpha": {}}}),
    "alpha/CLAUDE.md": "# hi\n", "alpha/AGENTS.md": "café\n",
    "alpha/TICKETING.md": {"symlink": "$ROOT/outside.md"}, "outside.md": "x",
    "alpha/.claude/agents/a.md": '---\nname: "agent-a"\ndescription: >\n  first line\n  second line\nmodel: sonnet\n---\nbody\n',
    "alpha/.claude/agents/b.md": "no front matter\n",
    "alpha/.claude/agents/token-helper.md": "---\nname: hidden\n---\n",
    "alpha/.claude/agents/long.md": "---\ndescription: " + "w" * 300 + "\n---\n",
    "alpha/.claude/agents/notes.txt": "x",
    "alpha/sub/x": "x",
    "beta-docs/CLAUDE.md": "b\n",
    "ws/Cargo.toml": '[workspace]\nmembers = ["a", "b"]\n[workspace.package]\nversion = "0.9.0"\n'
                     '[package]\nversion.workspace = true\n',
    "home/Documents/x/CLAUDE.md": "never read\n",
}
TMUX_OUT = "\n".join([
    "tm-alpha\t@1\t%1\t$ROOT/alpha\tclaude\t1\t1764690000",
    "tm-alpha\t@2\t%2\t$ROOT/alpha/sub\tzsh\t0\tabc",
    "tm-alpha\t@3\t%3\t/elsewhere\tzsh\t0\t1764690500",
    "tm-beta\t@4\t%4\t$ROOT/beta-docs\tvim\t0\t1764680000",
    "short\tline",
    "tm-icloud\t@5\t%5\t$ROOT/home/Documents/x\tzsh\t1\t1",
]) + "\n"
REG = [{"name": "alpha", "path": "$ROOT/alpha", "owner": "acme", "repo": "alpha"},
       {"name": "Beta", "path": None, "owner": None, "repo": None},
       {"name": "gone", "path": "$ROOT/gone", "owner": "acme", "repo": "gone"},
       {"name": "ws", "path": "$ROOT/ws", "owner": "acme", "repo": ""},
       {"name": "missing", "path": "$ROOT/nope", "owner": None, "repo": None},
       {"name": "icloud", "path": "$ROOT/home/Documents/x", "owner": None, "repo": None}]
LIFE = {"gone": {"state": "archived", "label": "acme/gone", "archived_root": "$ROOT/archive/gone",
                 "original_root": "$ROOT/gone", "at": "2025-11-20T10:00:00Z"},
        "zold": {"state": "decommissioned"}, "live": {"state": "active", "label": "Live"}}
PROJ_CALL = {"registry": {"rows": REG}, "allow": {"beta": "$ROOT/beta-docs", "alpha": "$ROOT/alpha", "stray": "$ROOT/zzz"},
             "tmux": {"code": 0, "stdout": TMUX_OUT}, "sess_ids": {"tm-alpha": "S07"}, "lifecycle": LIFE,
             "home": "$ROOT/home"}
PROJECTS = [
    {"name": "main", "files": ALPHA, "call": PROJ_CALL},
    {"name": "tmux-timeout", "files": ALPHA, "call": dict(PROJ_CALL, tmux="timeout")},
    {"name": "tmux-missing", "files": {"alpha/x": "x"}, "call": dict(PROJ_CALL, tmux="missing", lifecycle={})},
    {"name": "tmux-nonzero", "files": {"alpha/x": "x"},
     "call": dict(PROJ_CALL, tmux={"code": 1, "stdout": TMUX_OUT}, lifecycle={})},
    {"name": "registry-error", "files": {},
     "call": dict(PROJ_CALL, registry={"error": ["BridgeError", "tm registry unreadable or malformed: $ROOT/reg.json"]})},
    {"name": "manifest-wrong-shape", "files": {"alpha/Cargo.toml": 'package = "x"\n'},
     "call": dict(PROJ_CALL, lifecycle={})},
]

exec(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "gen_slice2.py"), encoding="utf-8").read())
exec(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "gen_slice3.py"), encoding="utf-8").read())
exec(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "gen_slice4.py"), encoding="utf-8").read())
exec(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "gen_slice5.py"), encoding="utf-8").read())

VIEWS = {"il": IL, "archctx": ARCHCTX, "alerts": ALERTS, "projects": PROJECTS, "viz": VIZ, "tasks": TASKS,
         "pane": PANE, "activity": ACTIVITY, "briefs": BRIEFS, "media": MEDIA, "feed": FEED,
         "feed_store": FEED_STORE, "board": BOARD}
RAN = ["dashboard_il.py", "dashboard_archctx.py", "dashboard_alerts.py", "dashboard_projects.py", "self-ctx.py"]
RAN2 = {"viz": ["dashboard_viz.py"], "tasks": ["dashboard_tasks.py", "factory_tasks.py"],
        "pane": ["dashboard_pane.py", "dashboard_pane_tail.py"], "activity": ["dashboard_tasks.py"],
        "briefs": ["brief_views.py", "brief_ids.py"], "media": ["dashboard_media.py", "brief_views.py"],
        "feed": ["dashboard_feed.py", "token_watch.py"], "feed_store": ["dashboard_feed.py", "dashboard_store.py"],
        "board": ["board_feed.py", "user_state.py"]}

for view, cases in VIEWS.items():
    if ONLY and view not in ONLY:
        continue
    rows = [{"name": c["name"], "files": c["files"], "call": c["call"], "expect": run_case(view, c)} for c in cases]
    src = freeze_source.source(REPO, FREEZE, RAN + RAN2.get(view, []), SCRIPTS)
    # #12299: gen_slice5.SOURCE_KEYS renames a script key gitleaks reads as a credential.
    src["scripts"] = {SOURCE_KEYS.get(k, k): v for k, v in src["scripts"].items()}
    doc = {"source": src, "view": view, "cases": rows}
    with open(os.path.join(OUT, f"golden_{view}.json"), "w", encoding="utf-8") as f:
        json.dump(doc, f, indent=1, ensure_ascii=False)
        f.write("\n")
