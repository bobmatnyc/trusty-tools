"""Records the W3d2 and W3d3 task-script replay fixtures (#12471 item e, the #12293 AC1 replay clause).

Why: AC1 asks for a replay of recorded transcript and `tasks.db` inputs with zero diffs in stdout, stderr, exit code
and written files. Every input here is synthetic: `aq-` ledger ids, `pm-alpha`-style session names, a `tasks.sql`
dump for the SQLite store, and `pm-messages.jsonl` lines for the PM transcript. Nothing is copied from live data.
What: for each case, lays its input files into a fresh temp directory, copies the script's `driver.py` beside the
frozen Python scripts as `w3d_<script>_driver.py`, and runs `trusty-architect-replay record` with a frozen clock,
writing `<script>/<case>.json` next to this file. The frozen scripts are an export of the Architect checkout at a
recorded SHA (`git archive <sha> scripts | tar -x`) into a temp directory; nothing runs inside the live checkout.
Usage: python3 -I -B gen_tasks_w3d.py <exported scripts dir> <trusty-architect-replay binary> [script...]
Test: tests/replay_tasks_w3d.rs.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
CLOCK = 1795784400            # 2026-11-27T13:00:00Z
SHADOW = "local/cache/shadow"
# A trial log an earlier run left: a dry run leaves it as it is (the `*-no-log` cases run without one).
PRIOR_LOG = {f"{SHADOW}/dashboard-writes.jsonl": '{"op":"update","coll":"items","id":"T0a","if_version":1,"data":{}}\n'}
STORE = "local/owner-queue"
LEDGER = "local/il/.trusty-mpm/datg/state.json"
# #12897: tm's config.toml under the sandbox HOME, refuse mode for the relay check (task_tag).
REFUSE = {".trusty-mpm/config.toml": '[pm]\ntask_ref_mode = "refuse"\n'}
# #13308: refuse is the default, so a warn case names the opt-out.
WARN = {".trusty-mpm/config.toml": '[pm]\ntask_ref_mode = "warn"\n'}


def dump(v):
    return json.dumps(v, indent=1) + "\n"


def jsonl(rows):
    return "".join(json.dumps(r) + "\n" for r in rows)


def docs(coll, rows):
    """{path: text} for dashboard documents `(id, version, data)` in the dir layout."""
    return {f"{STORE}/{coll}/{i}.json": dump({**d, "version": v}) for i, v, d in rows}


def ledger(tasks, code="aq", goals=(), session=None, path=LEDGER):
    st = {"code": code, "v": 7, "next": {"G": "03", "D": "01", "A": "01", "T": "3a"}, "goals": list(goals), "items": [], "tasks": list(tasks),
          "session": session or {}}
    return {path: dump(st)}


def case(name, argv, files=None, env=None, stdin=None, fakes=None):
    return {"name": name, "argv": argv, "files": files or {}, "env": env or {}, "stdin": stdin, "fakes": fakes}


# ---- task_tag ---------------------------------------------------------------------------------------------------

def task_tag():
    relay = ["relay-check", "--kind", "task-assign", "--session", "pm-alpha"]
    old = {f"{SHADOW}/task-compliance.jsonl": jsonl([{"ts": "2026-11-26T09:00:00Z", "kind": "relay", "who": "pm-beta",
                                                       "reason": "task-assign relay without a Task token"}])}
    # #12897: the mode is `[pm] task_ref_mode` only; TASK_TAG_MODE and local/task-mode are named and ignored.
    return [
        case("has-tag-il", ["has-tag", "please run it\nTask: aq-T0b@1127"]),
        case("has-tag-dash", ["has-tag", "Task: T1a"]),
        case("has-tag-none", ["has-tag", "no task token here; Task:aq-T0bx is glued"]),
        case("relay-warn", relay + ["build the parser"], files=WARN),
        case("relay-warn-appends", relay + ["build the parser"], files={**old, **WARN}),
        case("relay-no-config", relay + ["build the parser"]),   # #13308: the default refuses
        case("relay-refuse-config", relay + ["build the parser"], files=REFUSE),
        case("relay-bad-config", relay + ["build the parser"],
             files={".trusty-mpm/config.toml": '[pm]\ntask_ref_mode = "strict"\n'}),
        case("relay-removed-env", relay + ["build the parser"], files=WARN, env={"TASK_TAG_MODE": "refuse"}),
        case("relay-removed-file", relay + ["build the parser"], files={"local/task-mode": "refuse\n", **WARN}),
        case("relay-tagged", relay + ["Task: aq-T0b build the parser"], files=REFUSE),
        case("relay-dash-id", relay + ["Task: T1a build the parser"], files=REFUSE),
        case("relay-no-task", relay + ["--no-task", "build the parser"], files=REFUSE),
        case("relay-owner", relay + ["--owner", "build the parser"], files=REFUSE),
        case("relay-urgent", relay + ["--urgent", "build the parser"], files=REFUSE),
        case("relay-urgent-text", relay + ["  URGENT: build the parser"], files=REFUSE),
        case("relay-other-kind", ["relay-check", "--kind", "status", "build the parser"], files=REFUSE),
        case("relay-voice", relay + ["[Owner via Codex] build the parser"], files=REFUSE),
    ]


# ---- task_steer -------------------------------------------------------------------------------------------------

def steer_store():
    return docs("items", [
        ("T1a", 3, {"kind": "task", "status": "open", "il": "aq-T0b", "title": "parser",
                    "steer_requests": [{"text": "older", "at": "2026-11-25T00:00:00Z"},
                                       {"text": "go left", "at": "2026-11-26T00:00:00Z"}, "junk"]}),
        ("T1b", 1, {"kind": "task", "status": "running", "task": "aq-T1c", "title": "lexer"}),
        ("T1c", 2, {"kind": "task", "status": "done", "il": "aq-T2d", "title": "closed"}),
        ("D1d", 1, {"kind": "decision", "status": "answered", "task": "aq-T0b", "answer": "ship it"}),
    ])


def task_steer():
    s = steer_store()
    return [
        case("add-by-il", ["add", "aq-T0b", "go   right\nnow", "--by", "pm-relay"], files=s),
        case("add-by-id-by", ["add", "T1b", "first step", "--by", "relay"], files=s),
        case("add-by-task", ["add", "aq-T1c", "café wide", "--by", "pm-relay"], files=s),
        case("add-repeat-newest", ["add", "aq-T0b", " go left ", "--by", "pm-relay"], files=s),
        case("add-long-text", ["add", "T1b", "step " * 299 + "a\tb  " + "x" * 80, "--by", "pm-relay"], files=s),
        case("add-closed-task", ["add", "aq-T2d", "reopen", "--by", "x"], files=s),
        case("add-unknown-id", ["add", "aq-Tzz", "nothing", "--by", "x"], files=s),
        case("add-blank-text", ["add", "T1b", "   ", "--by", "x"], files=s),
        case("add-env-root", ["add", "T1b", "from env", "--by", "x"], files={k.replace(STORE, "q"): v for k, v in s.items()},
             env={"DASHBOARD_ROOT": "{ROOT}/q"}),
        case("too-few-args", ["add", "T1b"], files=s),
        case("by-without-value", ["add", "T1b", "text", "--by"], files=s),
        # #12294: a refused update (the trial log cannot be written) names the task at 2b2096bf06.
        case("add-write-refused", ["add", "T1b", "blocked step", "--by", "x"],
             files=dict(s, **{"local/cache/shadow": "not a directory\n"})),
    ]


# ---- task_reconcile ---------------------------------------------------------------------------------------------

TASKS_SQL = """CREATE TABLE msgs (id INTEGER PRIMARY KEY, col TEXT, task_id TEXT, model TEXT,
  in_tokens INTEGER, out_tokens INTEGER, cache_write INTEGER, cache_read INTEGER);
INSERT INTO msgs (col, task_id, model, in_tokens, out_tokens, cache_write, cache_read) VALUES
  ('aq-T0b', NULL, 'claude-opus-x', 12000, 2500, 300, 9000),
  ('aq-T0b', NULL, 'claude-opus-x', 8000, 1500, 0, 4000),
  (NULL, 'aq-T0b', 'claude-sonnet-y', 900, 150, 50, 100),
  ('aq-T1c', NULL, 'claude-sonnet-y', 30000, 6000, 1000, 20000),
  ('aq-T1c', NULL, 'claude-sonnet-y', 500, 40, 0, 0),
  ('aq-T2d', NULL, NULL, 70, 30, 0, 0),
  ('aq-T3e', NULL, 'claude-opus-x', 4000, 800, 0, 0),
  (NULL, NULL, 'claude-opus-x', 600, 60, 6, 66),
  (NULL, NULL, NULL, 10, 1, 0, 0);
"""
OLD_SQL = "CREATE TABLE msgs (id INTEGER PRIMARY KEY, col TEXT, in_tokens INTEGER);\n"


def reconcile_ledger():
    return ledger([
        {"id": "aq-T0b", "status": "open", "goal": "aq-G01", "title": "parser", "est_in": 20000, "est_out": 4000},
        {"id": "aq-T1c", "status": "running", "goal": "aq-G01", "title": "lexer", "est_in": 25000, "est_out": 5000,
         "act_in": 30000, "act_out": 6000},
        {"id": "aq-T2d", "status": "done", "goal": "aq-G02", "title": "docs"},
        {"id": "aq-T3e", "status": "open", "goal": "", "title": "spike", "to": "", "outcome": "", "priority": 2, "est_in": 0},
    ], goals=[{"id": "aq-G01", "rank": 1, "title": "parse", "finish": "", "status": "active", "maps": ""},
                {"id": "aq-G02", "rank": 2, "title": "ship", "finish": "", "status": "active", "maps": ""}])


def task_reconcile():
    io = ["--db", "local/cache/tasks.db", "--il", "local/il"]
    full = {"local/cache/tasks.sql": TASKS_SQL, **reconcile_ledger()}
    pushed = {f"{SHADOW}/task-reconcile-push.json": json.dumps({"aq-T0b": CLOCK - 60}) + "\n"}
    return [
        case("unattributed", ["unattributed"] + io, files=full),
        case("show-task", ["show", "aq-T0b"] + io, files=full),
        case("show-not-in-ledger", ["show", "aq-T9z"] + io, files=full),
        case("rollup-text", ["rollup"] + io, files=full),
        case("rollup-json", ["rollup", "--json"] + io, files=full),
        case("push-dry-run", ["push", "--dry-run"] + io, files=full),
        case("push", ["push"] + io, files=full),
        case("push-throttled", ["push"] + io, files={**full, **pushed}),
        case("set-est", ["set-est", "aq-T3e", "--in", "4000", "--out", "+900"] + io, files=full),
        case("missing-db", ["show", "aq-T0b"] + io, files=reconcile_ledger()),
        case("db-without-usage", ["rollup"] + io, files={"local/cache/tasks.sql": OLD_SQL, **reconcile_ledger()}),
        case("set-est-no-ledger", ["set-est", "aq-T3e", "--in", "1", "--out", "2"] + io, files={}),
        case("set-est-needs-values", ["set-est", "aq-T3e"] + io, files=full),
        case("bad-cmd", ["forecast"] + io, files=full),
        case("bad-int", ["set-est", "aq-T3e", "--in", "lots"] + io, files=full),
    ]


# ---- goal_reconcile ---------------------------------------------------------------------------------------------

def goal_store():
    return {
        **docs("goals", [
            ("G01", 2, {"lifecycle": "active", "rank": 1, "kind": "directed", "title": "parse", "finish_line": "",
                        "sessions": ["pm-alpha", "pm-beta"]}),
            ("G02", 1, {"lifecycle": "active", "rank": "2", "kind": "factory", "title": "ship",
                        "sessions": ["pm-gamma"]}),
            ("G03", 1, {"lifecycle": "active", "kind": "directed", "finish_line": "all green", "sessions": []}),
            ("G04", 1, {"lifecycle": "done", "rank": 0, "kind": "directed"}),
        ]),
        **docs("items", [
            ("T1a", 1, {"kind": "task", "status": "open", "goal": "G01", "session": "pm-alpha",
                        "progress_at": "2026-11-27T08:00:00Z"}),
            ("T1b", 1, {"kind": "task", "status": "done", "goal": "G02", "updated": "2026-11-27T01:00Z"}),
            ("T1c", 1, {"kind": "task", "status": "done", "goal": "G02", "updated": "2026-11-20T01:00:00Z"}),
            ("D1d", 1, {"kind": "decision", "status": "open", "goal": "G01"}),
        ]),
    }


def goal_files():
    return {
        **goal_store(),
        **ledger([
            {"id": "aq-T0b", "status": "open", "maps": "G02", "progress_at": "2026-11-27T09:30Z"},
            {"id": "aq-T1c", "status": "parked", "goal": "aq-G01", "progress_at": "2026-11-27T10:00:00Z"},
            {"id": "aq-T2d", "status": "done", "maps": "G03"},
        ], goals=[{"id": "aq-G01", "maps": "G01"}]),
        "local/improvements/runs/2026-11-24-curator.md": "# run\n",
        "local/improvements/runs/notes.md": "# not a run\n",
        "local/improvements/ledger.jsonl": jsonl([
            {"ts": "2026-11-20T00:00:00Z", "event": "filed"},
            {"ts": "2026-11-25T12:00:00Z", "event": "added"},
            {"ts": "2026-11-26T12:00Z", "event": "added"},
            {"ts": "2026-11-24T12:00:00Z", "event": "added"},
        ]) + "not json\n[1]\n",
    }


TMUX = {"tmux": [{"stdout": "pm-alpha\npm-gamma\n", "stderr": "", "exit": 0}]}
NO_TMUX_SERVER = {"tmux": [{"stdout": "", "stderr": "no server running\n", "exit": 1}]}


def goal_reconcile():
    io = ["--root", STORE, "--il", "local/il", "--improvements", "local/improvements"]
    f = goal_files()
    notes = {"local/notes.json": json.dumps({"G01": "on track", "G02": {"note": "slow", "flags": ["no_work"]}}) + "\n"}
    fresh = {k: v for k, v in f.items() if "improvements" not in k}
    fresh["local/improvements/runs/2026-11-27-curator.md"] = "# run\n"
    return [
        case("read", io, files=f, fakes=TMUX),
        case("no-tmux-server", io, files=f, fakes=NO_TMUX_SERVER),
        case("il-missing", io[:2] + ["--il", "local/none"] + io[4:], files=f, fakes=TMUX),
        case("apply-notes", io + ["--apply", "--note-file", "local/notes.json"], files={**f, **notes}, fakes=TMUX),
        case("apply-clears-marker", io + ["--apply", "--note-file", "local/notes.json"],
             files={**fresh, **notes, f"{SHADOW}/consolidation-due.json": "{}\n"}, fakes=TMUX),
        case("apply-without-note-file", io + ["--apply"], files=f, fakes=TMUX),
        case("apply-unknown-goal", io + ["--apply", "--note-file", "local/notes.json"],
             files={**f, "local/notes.json": json.dumps({"G09": "x"}) + "\n"}, fakes=TMUX),
        case("bad-arg", io + ["--today"], files=f),
    ]


# ---- factory_tasks ----------------------------------------------------------------------------------------------

def factory_files():
    alpha = {"session": "pm-alpha", "actions": ["review issues"], "cadence": "daily", "last_run_at": "2026-11-25T06:00:00Z",
             "next_due": "2026-11-26T06:00:00Z", "state": "moving"}
    gamma = {"session": "pm-gamma", "actions": ["review issues"], "cadence": "12h", "last_run_at": None,
             "next_due": "2026-11-27T10:30:00Z"}
    return {
        **docs("goals", [("G01", 1, {"kind": "factory", "lifecycle": "active", "sessions": ["pm-alpha", "pm-beta", "pm-gamma", "pm-eps"]}),
                         ("G02", 1, {"kind": "factory", "lifecycle": "done", "sessions": ["pm-zeta"]})]),
        **docs("sessions", [("S01", 1, {"name": "pm-beta", "status": "Parked: waiting"}),
                            ("S02", 1, {"name": "pm-eps", "status": "Exited: moved", "goal": "G01 factory"}),
                            ("S03", 1, {"name": "pm-gamma", "status": "Active"})]),
        **docs("items", [("T1a", 4, {"kind": "task", "status": "open", "title": "pm-alpha: no run reported yet",
                                     "factory": alpha, "progress": {"pct": 100}}),
                         ("T1b", 2, {"kind": "task", "status": "open", "title": "gamma run", "factory": gamma}),
                         ("T1c", 1, {"kind": "task", "status": "done", "title": "old"})]),
        "inbox/pm-messages.jsonl": jsonl([
            {"ts": "2026-11-27T07:00:00Z", "kind": "done", "session": "mcp:pm-alpha",
             "text": "summary: factory run, 3 issues closed and 1 raised\nmore"},
            {"ts": "2026-11-27T08:00:00Z", "kind": "done", "session": "pm-alpha", "text": "deploy summary"},
            {"ts": "2026-11-26T07:00:00Z", "kind": "done", "sender": "pm-delta", "text": "Factory run done. Next line."},
            {"ts": "2026-11-27T09:00:00Z", "kind": "progress", "session": "pm-gamma", "text": "factory run half way"},
        ]) + "not json pm-alpha\n",
        "local/rig.json": dump({"factory_sessions": ["pm-delta", "pm-alpha"]}),
        **PRIOR_LOG,
    }


def factory_tasks():
    f = factory_files()
    return [
        case("seed-dry-run", ["seed", "--dry-run"], files=f),
        case("seed-dry-run-2x", ["seed", "--dry-run", "--cadence", "2x-daily"], files=f),
        case("seed-dry-run-no-log", ["seed", "--dry-run"], files={k: v for k, v in f.items() if k not in PRIOR_LOG}),
        case("seed-dry-run-ids", ["seed", "--dry-run"],
             files={**f, "local/rig.json": dump({"factory_sessions": ["pm-delta", "pm-theta", "pm-iota"]})}),
        case("check", ["check"], files=f),
        case("check-root", ["check", "--root", "{ROOT}/q"],
             files={k.replace(STORE, "q"): v for k, v in f.items()}),
        case("seed-bad-cadence", ["seed", "--dry-run", "--cadence", "weekly"], files=f),
        case("usage-no-cmd", ["--dry-run"], files=f),
    ]


# ---- work_driver ------------------------------------------------------------------------------------------------

def il_state(tasks, session=None):
    return dump({"code": "aq", "v": 7, "next": {"T": "3a"}, "goals": [], "items": [], "tasks": tasks,
                 "session": session or {}})


def driver_files(cycle, state=None, rig=None):
    f = {
        "local/ils/alpha.json": il_state([{"id": "aq-T0b", "status": "open"}, {"id": "aq-T1c", "status": "done"}]),
        "local/ils/beta.json": il_state([{"id": "aq-T2d", "status": "running"}],
                                        {"waiting_on": [{"who": "Owner", "what": "approve aq-T2d"}],
                                         "owed": [{"ref": "R1", "check": "ci green"}]}),
        "local/ils/gamma.json": il_state([{"id": "aq-T3e", "status": "open"}],
                                         {"waiting_on": [{"who": "pat", "what": "answer on aq-T3e"}]}),
        "local/ils/broken.json": "{not json\n",
        "local/cycle.json": dump(cycle),
    }
    if state is not None:
        f[f"{SHADOW}/work-driver-state.json"] = json.dumps(state) + "\n"
    if rig is not None:
        f["local/rig.json"] = dump(rig)
    return f


IDLE = CLOCK - 3600


def work_driver():
    ils = {"pm-alpha": "local/ils/alpha.json", "pm-beta": "local/ils/beta.json", "pm-gamma": "local/ils/gamma.json",
           "pm-broken": "local/ils/broken.json"}
    base = {"panes": [["pm-alpha", IDLE], ["pm-beta", IDLE], ["pm-gamma", IDLE], ["pm-broken", IDLE],
                      ["pm-nobody", IDLE], ["tm-architect-setup", IDLE], ["pm-short", CLOCK - 60], ["pm-busy", None]],
            "band": "open", "projection": 50.0, "multi": None, "quiet": [], "il": ils}
    gated = lambda **kw: {**base, **kw}
    capped = {"pm-alpha": {"sent": [CLOCK - 7200, CLOCK - 5400, CLOCK - 4000], "episode": IDLE - 1}}
    rig = {"work_driver_skip": ["pm-nobody"], "owner_handles": ["Pat"]}
    return [
        case("dry-run", ["--dry-run", "--cycle", "local/cycle.json"], files=driver_files(base)),
        case("send-cycle", ["--cycle", "local/cycle.json"], files=driver_files(base)),
        case("rig-skip-and-owner", ["--cycle", "local/cycle.json"], files=driver_files(base, rig=rig)),
        case("repeat-episode", ["--cycle", "local/cycle.json"],
             files=driver_files(base, state={"pm-alpha": {"sent": [CLOCK - 600], "episode": IDLE, "sent_ep": True},
                                            "pm-gone": {"sent": [CLOCK - 100]}, "pm-old": {"sent": [CLOCK - 90000]}})),
        case("cap-alert", ["--cycle", "local/cycle.json"], files=driver_files(base, state=capped)),
        case("band-closed", ["--cycle", "local/cycle.json"], files=driver_files(gated(band="closed"))),
        case("projection-high", ["--cycle", "local/cycle.json"], files=driver_files(gated(projection=97.4))),
        case("projection-unknown", ["--cycle", "local/cycle.json"], files=driver_files(gated(projection=None))),
        case("multi-gates", ["--cycle", "local/cycle.json"],
             files=driver_files(gated(multi={"pct": 96.0, "left": 10.0}, quiet=["pm-gamma"]))),
        case("multi-no-capacity", ["--cycle", "local/cycle.json"], files=driver_files(gated(multi={"pct": 20, "left": 0}))),
        case("missing-cycle", ["--cycle", "local/none.json"], files=driver_files(base)),
        case("bad-pane", ["--cycle", "local/cycle.json"], files=driver_files(gated(panes=[["pm-alpha", "soon"]]))),
        case("no-cycle-arg", ["--dry-run"], files=driver_files(base)),
    ]


# ---- task_pulse -------------------------------------------------------------------------------------------------

def pulse_files():
    proj = {"proj-a/.trusty-mpm/datg/state.json": il_state([
        {"id": "aq-T0b", "status": "open", "title": "parser", "last_signal_at": "2026-11-27T09:00:00Z"},
        {"id": "aq-T1c", "status": "running", "title": "lexer", "created": "2026-11-20T00:00Z"},
        {"id": "aq-T2d", "status": "parked", "title": "docs"},
        {"id": "aq-T3e", "status": "open", "title": "spike"},
    ]), "proj-b/.trusty-mpm/datg/state.json": dump({"code": "bq", "v": 7, "next": {}, "goals": [], "items": [],
                                                    "tasks": [{"id": "bq-T0b", "status": "open", "title": "only"}],
                                                    "session": {"wip_cap": 0}})}
    sched = {"sessions": [{"name": "pm-alpha", "project": "proj-a", "code": "aq"},
                          {"name": "pm-beta", "project": "proj-b", "code": "bq"},
                          {"name": "pm-dup", "project": "proj-a", "code": "aq"},
                          {"name": "pm-none", "project": "nowhere", "code": "zq"}, {"name": "no-project"}]}
    items = docs("items", [
        ("T1a", 1, {"kind": "task", "status": "open", "il": "aq-T0b", "title": "parser", "session": "pm-alpha",
                    "last_signal_at": "2026-11-25T10:00:00Z", "last_msg_at": "2026-11-27T10:00Z",
                    "refs": ["acme/widgets#12", "ci:acme/widgets:main"]}),
        ("T1b", 1, {"kind": "task", "status": "open", "title": "never signalled", "created": "2026-11-26T05:00:00Z",
                    "refs": ["git:proj-a:main"]}),
        ("T1c", 1, {"kind": "task", "status": "open", "parked": True, "created": "2026-11-01T00:00:00Z"}),
        ("T1d", 1, {"kind": "task", "status": "done", "created": "2026-11-01T00:00:00Z"}),
        ("T1e", 1, {"kind": "task", "status": "open", "created": "2026-11-27T10:00:00Z", "refs": ["nothing:here"]}),
        ("T1f", 2, {"kind": "task", "status": "open", "il": "aq-T3e", "title": "fresh signal",
                    "last_signal_at": "2026-11-27T10:30:00Z", "refs": ["acme/widgets#13"]}),
    ])
    msgs = jsonl([
        {"ts": "2026-11-27T10:00:00Z", "kind": "progress", "session": "mcp:pm-alpha", "text": "did it\nTask: aq-T0b@1127"},
        {"ts": "2026-11-27T09:00:00Z", "kind": "done", "sender": "pm-alpha", "text": "no tag"},
        {"ts": "2026-11-26T09:00:00Z", "kind": "blocker", "session": "pm-beta", "text": "Task: T1b stuck"},
        {"ts": "2026-11-26T09:00:00Z", "kind": "chat", "session": "pm-beta", "text": "not reportable"},
        {"ts": "2026-11-01T09:00:00Z", "kind": "progress", "session": "pm-beta", "text": "too old"},
        {"ts": "2026-11-28T09:00:00Z", "kind": "progress", "session": "pm-beta", "text": "from the future"},
        {"kind": "progress", "session": "pm-beta", "text": "no time"},
    ]) + "not json\n[1]\n"
    misses = jsonl([{"ts": "2026-11-26T00:00:00Z", "kind": "relay", "who": "pm-alpha", "reason": "x"},
                    {"ts": "2026-10-01T00:00:00Z", "kind": "relay", "who": "pm-alpha", "reason": "old"}])
    return {**proj, **items, "local/il-schedule.json": dump(sched), "inbox/pm-messages.jsonl": msgs,
            f"{SHADOW}/task-compliance.jsonl": misses, f"{SHADOW}/task-pulse-rejects.jsonl": misses + "junk\n",
            f"{SHADOW}/task-pulse-orphans.jsonl": ""}


GH = {"gh": [
    {"argv": ["pr", "view", "12", "-R", "acme/widgets", "--json", "updatedAt,statusCheckRollup"],
     "stdout": json.dumps({"updatedAt": "2026-11-26T12:00:00Z",
                           "statusCheckRollup": [{"completedAt": "2026-11-26T13:00:00Z"}, "x"]}), "exit": 0},
    {"argv": ["run", "list", "-R", "acme/widgets", "-b", "main", "-L", "1", "--json", "createdAt,updatedAt"],
     "stdout": json.dumps([{"createdAt": "2026-11-26T14:00:00Z", "updatedAt": "2026-11-26T14:30:00Z"}]), "exit": 0},
    {"argv": ["pr", "view", "13", "-R", "acme/widgets", "--json", "updatedAt,statusCheckRollup"],
     "stdout": json.dumps({"updatedAt": "2026-11-27T10:00:00Z"}), "exit": 0},
], "git": [{"stdout": "", "stderr": "fatal: not a git repository\n", "exit": 128}]}


def task_pulse():
    f = pulse_files()
    return [
        case("stale-text", ["stale"], files=f),
        case("stale-json", ["stale", "--json", "--hours", "30"], files=f),
        case("stale-none", ["stale", "--hours", "1000"], files=f),
        case("wip-text", ["wip"], files=f),
        case("wip-json", ["wip", "--json"], files=f),
        case("compliance-text", ["compliance"], files=f),
        case("compliance-json", ["compliance", "--days", "3", "--json"], files=f),
        case("status", ["status"], files=f),
        case("status-empty", ["status"], files={}),
        case("signals-dry-run", ["signals", "--dry-run"], files={**f, **PRIOR_LOG}, fakes=GH),
        case("signals-dry-run-no-log", ["signals", "--dry-run"], files=f, fakes=GH),
        case("signals", ["signals"], files=f, fakes=GH),
        case("dash-root-env", ["stale"], files={k.replace(STORE, "q"): v for k, v in f.items()},
             env={"DASHBOARD_ROOT": "{ROOT}/q"}),
        case("bad-verb", ["sweep"], files=f),
        case("bad-hours", ["stale", "--hours", "soon"], files=f),
    ]


SCRIPTS = {"task_tag": task_tag, "task_steer": task_steer, "task_reconcile": task_reconcile,
           "goal_reconcile": goal_reconcile, "factory_tasks": factory_tasks, "work_driver": work_driver,
           "task_pulse": task_pulse}


def record(recorder, prog, script, c, tmp):
    seed = os.path.join(tmp, "seed")
    shutil.rmtree(seed, ignore_errors=True)
    os.makedirs(seed)
    for rel, text in c["files"].items():
        p = os.path.join(seed, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as fh:
            fh.write(text)
    cmd = [recorder, "record", "--clock", str(CLOCK), "--out", os.path.join(HERE, script, c["name"] + ".json")]
    for top in sorted(os.listdir(seed)):
        cmd += ["--seed", f"{os.path.join(seed, top)}={top}"]
    for k, v in c["env"].items():
        cmd += ["--env", f"{k}={v}"]
    if c["stdin"] is not None:
        sf = os.path.join(tmp, "stdin.txt")
        with open(sf, "w", encoding="utf-8") as fh:
            fh.write(c["stdin"])
        cmd += ["--stdin-file", sf]
    if c["fakes"]:
        ff = os.path.join(tmp, "fakes.json")
        with open(ff, "w", encoding="utf-8") as fh:
            json.dump(c["fakes"], fh)
        cmd += ["--fakes", ff]
    cmd += ["--", prog] + c["argv"]
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode:
        sys.exit(f"{script}/{c['name']}: {r.stderr.strip()}")


def main(argv):
    scripts_dir, recorder = argv[0], argv[1]
    for script in argv[2:] or list(SCRIPTS):
        prog = os.path.join(scripts_dir, f"w3d_{script}_driver.py")
        shutil.copyfile(os.path.join(HERE, script, "driver.py"), prog)
        for old in os.listdir(os.path.join(HERE, script)):
            if old.endswith(".json"):
                os.remove(os.path.join(HERE, script, old))
        with tempfile.TemporaryDirectory() as tmp:
            cases = SCRIPTS[script]()
            for c in cases:
                record(recorder, prog, script, c, tmp)
        print(f"{script}: {len(cases)} recordings")


if __name__ == "__main__":
    main(sys.argv[1:])
