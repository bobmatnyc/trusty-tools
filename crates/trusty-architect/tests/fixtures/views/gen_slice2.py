"""Slice 2 of the view goldens (#12299): dashboard_viz.py, dashboard_tasks.py and factory_tasks.window_pct.

Run by gen.py (exec'd into its namespace before the recording loop, so it
uses gen.py's NOW, AR, sj, expand and CALLS). The frozen modules are imported
inside the calls only, so the slice-1 goldens' `source` records stay as they
were. Each case's `call.kind` picks the function: viz `build`, `tokens`
(read_token_state, optionally from a prefix file's state), `cached` (through
a pass-through cache, twice) and `items` (with_projects over tm's session
list); tasks `build`, `stream` and `window_pct`. The store, registry, cache,
clock and every root are fakes; tasks.db is built from SQL in the temp tree.
"""
import importlib
import tempfile
import types

# A temp name with "_" cannot be decoded (enc keeps it, _enc_name does not),
# so the recorder's roots use the alphabet the Rust test's tempdir uses.
tempfile._RandomNameSequence.characters = "abcdefghijklmnopqrstuvwxyz0123456789"


class FakeStore:
    """store.list_docs(coll): the case's documents; "error" raises."""

    def __init__(self, docs):
        self.docs = docs

    def list_docs(self, coll):
        v = self.docs.get(coll)
        if v == "error":
            raise OSError("collection unreadable")
        return v or []


class PassCache:
    """viz_cache.DiskSwr stand-in: computes on every get, keeping the cursor."""

    def __init__(self):
        self.cursor = None

    def get(self, name, schema, compute, wait=False):
        payload, cursor = compute({"cursor": self.cursor} if self.cursor is not None else None)
        self.cursor = cursor
        return {"name": name, "schema": schema, "payload": payload}


def _env(name, value):
    if value:
        os.environ[name] = value
    else:
        os.environ.pop(name, None)


def call_viz(c, root):
    dv = importlib.import_module("dashboard_viz")
    dp = importlib.import_module("dashboard_projects")
    _env("ARCHITECT_SESSION", c.get("architect_session_env"))
    kind = c["kind"]
    if kind == "tokens":
        prev = c.get("prev")
        if "prev_file" in c:
            prev = dv.read_token_state(c["prev_file"])
        return dv.read_token_state(c["file"], prev)
    if kind == "items":
        _env("TRUSTY_MPM_ROOT", c["mpm_root"])
        dv._SESSION_MEMO[0] = (None, {})
        try:
            return dv.with_projects(c["docs"])
        finally:
            os.environ.pop("TRUSTY_MPM_ROOT", None)
    store = FakeStore(c["store"])
    if kind == "cached":
        real_time = dv.time
        dv.time = types.SimpleNamespace(time=lambda: NOW)
        try:
            cache = PassCache()
            first = dv.cached(cache, store, c["token_file"], c["projects"], c["schedule"], c["architect_il"], NOW,
                              c["days"], registry=c["registry"]["rows"])
            second = dv.cached(cache, store, c["token_file"], c["projects"], c["schedule"], c["architect_il"], NOW,
                               c["days"], registry=c["registry"]["rows"])
            assert first == second, "the incremental refresh changed the payload"
            return second
        finally:
            dv.time = real_time
    registry = c["registry"].get("rows")
    real_reg = dp.registered_projects
    if "error" in c["registry"]:
        def raiser(root=None):
            raise OSError(c["registry"]["error"])
        dp.registered_projects = raiser
    try:
        return dv.build(store, c["token_file"], c["projects"], c["schedule"], c["architect_il"], NOW, c["days"],
                        registry=registry, projects_root=c["projects_root"])
    finally:
        dp.registered_projects = real_reg


def call_tasks(c, root):
    dt_ = importlib.import_module("dashboard_tasks")
    kind = c["kind"]
    if kind == "window_pct":
        ft = importlib.import_module("factory_tasks")
        return [ft.window_pct(f, now) for f, now in c["pairs"]]
    real_root, real_file = dt_.REPOS_ROOT, dt_.__file__
    dt_.REPOS_ROOT = c["repos_root"]
    dt_.__file__ = os.path.join(c["architect_root"], "scripts", "dashboard_tasks.py")
    try:
        store = FakeStore(c["store"])
        if kind == "stream":
            dt_._TITLES.update({"at": 0.0, "map": {}})
            return dt_.stream(store, c["il_dir"], c["since"], NOW, db=c["db"])
        return dt_.build(store, c["il_dir"], None, c["inbox"], NOW, c["days"], db=c["db"])
    finally:
        dt_.REPOS_ROOT, dt_.__file__ = real_root, real_file


CALLS["viz"] = call_viz
CALLS["tasks"] = call_tasks

# ---------------------------------------------------------------- viz cases


def tok(hour, project, out=None, turns=None, p50=None):
    r = {"hour": hour, "project": project}
    for k, v in (("out_tokens", out), ("turns", turns), ("ctx_p50", p50)):
        if v is not None:
            r[k] = v
    return json.dumps(r)


UUID = "12345678-1234-1234-1234-123456789abc"
TOKENS = "\n".join([
    tok("2025-12-02T17", "$ENCROOT-projects-acme-alpha", 100, 2, 1000),
    tok("2025-12-02T17", "$ENCROOT-projects-acme-alpha--claude-worktrees-wt1", "50", True, 7.9),
    tok("2025-12-02T16", "$ENCROOT-arch", 30, 1, 0),
    tok("2025-11-20T10", "$ENCROOT-projects-acme-old", 999, 1, 1),
    tok("2025-12-02T15", "$ENCROOT-reg-repo", 41),
    tok("2025-12-02T15", "$ENCROOT-reg-repo-sub", 42, 3, 10),
    tok("2025-12-02T14", "$ENCROOT-projects-other-gamma-repo", 43),
    tok("2025-12-02T14", "$ENCROOT-projects-acme-gamma-repo", 44),
    tok("2025-12-02T13", "$ENCROOT-projects-solo", 45),
    tok("2025-12-02T13", "$ENCROOT-projects-acme-gone-repo", 46),
    tok("2025-12-02T12", "-private-tmp-claude-501-$ENCROOT-reg-repo-" + UUID + "-scratchpad", 47),
    tok("2025-12-02T12", "-private-tmp-zzqx-w4b2-nope", 48),
    tok("2025-12-02T11", "-private-var-folders-zzqxnope-abc", 49),
    tok("2025-12-02T11", "-usr", 51),
    tok("2025-12-02T10", "-zzqx-none-at-all", 52),
    tok("2025-12-02T10|x", "-zzqx-pipe", 53),
    tok("2025-12-02T09", "$ENCROOT-zero", 0, 4, 9),
    "not json",
    "[1, 2]",
    json.dumps({"hour": "2025-12-02T09"}),
    json.dumps({"hour": "2025-12-02T09", "project": 5}),
    tok("2025-12-02T09", "$ENCROOT-bad", "abc"),
    tok("2025-12-02T09", "$ENCROOT-bad", [1]),
]) + "\n" + tok("2025-12-02T18", "$ENCROOT-half", 9)
SESSIONS = [
    {"id": "S01", "data": {"name": "tm-alpha-01", "goal": "Ggz · something", "project": "acme/alpha"}},
    {"id": "S02", "data": {"name": "tm-beta", "goal": "Standing · fleet", "project": "work on beta-repo"}},
    {"id": "S03", "data": {"name": "tm-gamma", "goal": "", "project": "other/gamma-repo"}},
    {"id": "S04", "data": {"name": "tm-regrepo", "goal": "Gab", "project": "acme/regrepo"}},
]
GOALS = [
    {"id": "Ggz", "data": {"title": "Goal z", "rank": 2, "sessions": ["tm-gamma"]}},
    {"id": "Gab", "data": {"rank": True, "sessions": "tm-delta tm-x"}},
    {"id": "Gcc", "data": {"lifecycle": "removed", "rank": 0, "sessions": ["tm-gamma"]}},
]
ARCHIVE = "\n".join([
    json.dumps({"kind": "task", "closed_at": "2025-12-01T10:00Z", "item": {"id": AR + "-Tgk", "title": "t" * 200}}),
    json.dumps({"kind": "task", "archived_at": "2025-11-01T10:00Z", "item": {"id": AR + "-Tgm", "title": "old"}}),
    json.dumps({"kind": "goal", "closed_at": "2025-12-01T11:00Z", "item": {"id": "x"}}),
    json.dumps({"kind": "task", "closed_at": "2025-12-01T12:00Z", "item": "not a dict"}),
    json.dumps({"kind": "task", "closed_at": "2025-12-02T09:00Z", "item": {"id": 7, "title": None}}),
    json.dumps({"kind": "task", "closed_at": "2025-12-02T08:00Z"}),
    "{bad",
    "",
]) + "\n"
VIZ_FILES = {
    "usage/token-hourly.jsonl": TOKENS,
    "projects/acme/alpha/README": "x", "projects/acme/old/README": "x", "projects/acme/gamma-repo/README": "x",
    "projects/other/gamma-repo/README": "x", "projects/solo": {"dir": True},
    "arch/README": "x", "reg/repo/sub/README": "x",
    "sched.json": sj({"sessions": [{"name": "tm-beta", "project": "$ROOT/beta"}]}),
    "archil/.trusty-mpm/datg/state.json": sj({"tasks": []}),
    "archil/.trusty-mpm/datg/archive.jsonl": ARCHIVE,
    "beta/.trusty-mpm/datg/state.json": sj({"tasks": []}),
    "beta/.trusty-mpm/datg/archive.jsonl": json.dumps(
        {"kind": "task", "closed_at": "2025-12-02T01:00Z", "item": {"id": "qb-Tgk", "title": "beta done"}}) + "\n",
}
VIZ_CALL = {"kind": "build", "store": {"sessions": SESSIONS, "goals": GOALS}, "token_file": "$ROOT/usage/token-hourly.jsonl",
            "projects": {"alpha": "$ROOT/projects/acme/alpha", "architect": "$ROOT/arch"},
            "schedule": "$ROOT/sched.json", "architect_il": "$ROOT/archil", "days": 7,
            "registry": {"rows": [{"name": "regrepo", "path": "$ROOT/reg/repo", "owner": "acme", "repo": "regrepo"},
                                  {"name": "nopath", "path": None, "owner": None, "repo": None}]},
            "projects_root": "$ROOT/projects", "architect_session_env": "tm-boss"}


def tokfile(n):
    return {"seq": json.dumps({"hour": "2025-12-02T1{i}", "project": "-zzqx-seq", "out_tokens": 3, "turns": 1,
                               "ctx_p50": 2}) + "\n", "count": n}


def head_changed(n):
    """tokfile(n)'s text with the first line's count changed (same length): only the head digest differs."""
    spec = tokfile(n)
    lines = [spec["seq"].replace("{i}", "%05d" % i) for i in range(n)]
    lines[0] = lines[0].replace('"out_tokens": 3', '"out_tokens": 4')
    return "".join(lines)


SMALL = tok("2025-12-02T17", "-zzqx-a", 5, 1, 2) + "\n" + tok("2025-12-02T17", "-zzqx-b", 6) + "\n"
SMALL_MORE = SMALL + tok("2025-12-02T18", "-zzqx-a", 7, 2, 3) + "\n" + tok("2025-12-02T18", "-zzqx-c", 8)
VIZ = [
    {"name": "main", "files": VIZ_FILES, "call": VIZ_CALL},
    {"name": "days-zero", "files": VIZ_FILES, "call": dict(VIZ_CALL, days=0)},
    {"name": "days-large", "files": VIZ_FILES, "call": dict(VIZ_CALL, days=999)},
    {"name": "missing-token-file-store-and-registry-errors", "files": {"sched.json": "[1,"},
     "call": dict(VIZ_CALL, store={"sessions": "error", "goals": "error"}, registry={"error": "registry unreadable"},
                  architect_session_env=None)},
    {"name": "token-hour-not-a-string", "files": {"usage/token-hourly.jsonl": json.dumps(
        {"hour": 17, "project": "-zzqx", "out_tokens": 1}) + "\n"}, "call": VIZ_CALL},
    {"name": "archive-not-utf8", "files": {"archil/.trusty-mpm/datg/state.json": "{}",
                                           "archil/.trusty-mpm/datg/archive.jsonl": {"hex": "7b7d0aff0a"}},
     "call": VIZ_CALL},
    {"name": "archive-at-not-a-string", "files": {"archil/.trusty-mpm/datg/state.json": "{}",
                                                  "archil/.trusty-mpm/datg/archive.jsonl": json.dumps(
                                                      {"kind": "task", "closed_at": 5, "item": {}}) + "\n"},
     "call": VIZ_CALL},
    {"name": "archive-too-big", "files": {"archil/.trusty-mpm/datg/state.json": "{}",
                                          "archil/.trusty-mpm/datg/archive.jsonl": {"repeat": " ", "count": (8 << 20) + 1},
                                          "archil/.trusty-mpm/datg/sub/state.json": "{}",
                                          "archil/.trusty-mpm/datg/sub/archive.jsonl": {"dir": True}},
     "call": VIZ_CALL},
    {"name": "tokens-full-scan", "files": {"t.jsonl": SMALL_MORE}, "call": {"kind": "tokens", "file": "$ROOT/t.jsonl"}},
    {"name": "tokens-cursor-at-end", "files": {"t.jsonl": SMALL},
     "call": {"kind": "tokens", "file": "$ROOT/t.jsonl", "prev_file": "$ROOT/t.jsonl"}},
    {"name": "tokens-cursor-mid-file", "files": {"t.jsonl": SMALL_MORE, "head.jsonl": SMALL},
     "call": {"kind": "tokens", "file": "$ROOT/t.jsonl", "prev_file": "$ROOT/head.jsonl"}},
    {"name": "tokens-cursor-past-4k", "files": {"t.jsonl": tokfile(120), "head.jsonl": tokfile(70)},
     "call": {"kind": "tokens", "file": "$ROOT/t.jsonl", "prev_file": "$ROOT/head.jsonl"}},
    {"name": "tokens-head-changed-past-4k", "files": {"t.jsonl": tokfile(120), "head.jsonl": head_changed(70)},
     "call": {"kind": "tokens", "file": "$ROOT/t.jsonl", "prev_file": "$ROOT/head.jsonl"}},
    {"name": "tokens-prefix-changed", "files": {"t.jsonl": SMALL_MORE, "head.jsonl": SMALL.replace("-zzqx-a", "-zzqx-z")},
     "call": {"kind": "tokens", "file": "$ROOT/t.jsonl", "prev_file": "$ROOT/head.jsonl"}},
    {"name": "tokens-cursor-past-end", "files": {"t.jsonl": SMALL, "long.jsonl": SMALL_MORE + "\n"},
     "call": {"kind": "tokens", "file": "$ROOT/t.jsonl", "prev_file": "$ROOT/long.jsonl"}},
    {"name": "tokens-corrupt-cursor-digests", "files": {"t.jsonl": SMALL},
     "call": {"kind": "tokens", "file": "$ROOT/t.jsonl",
              "prev": {"offset": 10, "head": "x", "tail": "y", "cells": {"h|d": [1, 2, 3]}}}},
    {"name": "tokens-missing-file", "files": {}, "call": {"kind": "tokens", "file": "$ROOT/none.jsonl"}},
    {"name": "tokens-corrupt-bytes", "files": {"t.jsonl": {"hex": "ff fe 0a".replace(" ", "") + SMALL.encode().hex()}},
     "call": {"kind": "tokens", "file": "$ROOT/t.jsonl"}},
    {"name": "cached-twice", "files": {"t.jsonl": SMALL_MORE + "\n", "arch/README": "x"},
     "call": {"kind": "cached", "store": {"sessions": SESSIONS, "goals": GOALS}, "token_file": "$ROOT/t.jsonl",
              "projects": {"zzqx-a": "/zzqx/a", "zzqx-b": "/zzqx/b", "zzqx-c": "/zzqx/c"}, "schedule": "$ROOT/none.json",
              "architect_il": None, "days": 99, "registry": {"rows": []}, "projects_root": "$ROOT/projects"}},
]

ITEMS = [
    {"id": "T01", "version": 3, "data": {"title": "a", "session": "tm-alpha"}},
    {"id": "T02", "version": 1, "data": {"session": "  tm-zeta-12 ", "project": "stale", "x": 1}},
    {"id": "T03", "version": 1, "data": {"session": "   "}},
    {"id": "T04", "version": 1},
    {"id": "T05", "version": 1, "data": {"session": 5}},
    {"id": "T06", "version": 1, "data": {"session": "tm-ws"}},
    {"id": "T07", "version": 1, "data": {"session": "tm-gone"}},
    {"id": "T08", "version": 1, "data": {"session": "tm-12"}},
    {"id": "T09", "version": 1, "data": {}},
]
TM_SESSIONS = {"sessions": {
    "a": {"tmux_name": "tm-gone", "state": "deleted", "source_id": "acme/old-repo"},
    "b": {"tmux_name": "tm-gone", "state": "running", "source_id": "acme/new-repo "},
    "c": {"tmux_name": "tm-ws", "workspace_path": "$ROOT/w/./alpha/", "source_id": "acme/ignored"},
    "d": {"tmux_name": "tm-alpha", "cwd": "$ROOT/w/beta", "source_id": "no-slash"},
    "e": {"tmux_name": "", "source_id": "acme/x"},
    "f": "not a record",
}}
PATHS = [{"alias": "alpha-alias", "path": "$ROOT/w/alpha"}, {"alias": "beta-alias", "path": "$ROOT/w/link"},
         {"alias": 5, "path": "$ROOT/w/x"}, "junk"]
ITEM_FILES = {"mpm/session-manager/sessions.json": sj(TM_SESSIONS), "mpm/project-paths.json": sj(PATHS),
              "w/beta/README": "x", "w/link": {"symlink": "$ROOT/w/beta"}}
VIZ += [
    {"name": "items-tm-list", "files": ITEM_FILES, "call": {"kind": "items", "mpm_root": "$ROOT/mpm", "docs": ITEMS}},
    {"name": "items-no-session-list", "files": {}, "call": {"kind": "items", "mpm_root": "$ROOT/mpm", "docs": ITEMS}},
    {"name": "items-corrupt-session-list", "files": {"mpm/session-manager/sessions.json": "{oops"},
     "call": {"kind": "items", "mpm_root": "$ROOT/mpm", "docs": ITEMS}},
]

# ---------------------------------------------------------------- tasks cases

SCHEMA = """
CREATE TABLE files (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, project TEXT NOT NULL, session TEXT NOT NULL,
  kind TEXT NOT NULL, agent TEXT NOT NULL DEFAULT '', what TEXT NOT NULL DEFAULT '', tm TEXT NOT NULL DEFAULT '',
  transcript TEXT NOT NULL DEFAULT '', agent_task TEXT);
CREATE TABLE msgs (msg_id TEXT PRIMARY KEY, file_id INTEGER NOT NULL, task_id TEXT NOT NULL, col TEXT, raw_task TEXT,
  origin TEXT NOT NULL DEFAULT '', ts REAL NOT NULL, out_tokens INTEGER NOT NULL, src TEXT NOT NULL,
  in_tokens INTEGER NOT NULL DEFAULT 0, cache_read INTEGER NOT NULL DEFAULT 0, cache_write INTEGER NOT NULL DEFAULT 0,
  model TEXT, ing REAL NOT NULL DEFAULT 0) WITHOUT ROWID;
"""
FILES_SQL = """
INSERT INTO files VALUES (1, '$ROOT/t/arch-s1.jsonl', '$ENCROOT-arch', 's1', 'main', '', '', 'tm-arch', '$ROOT/missing/s1.jsonl', NULL);
INSERT INTO files VALUES (2, '$ROOT/t/alpha-agent.jsonl', '$ENCROOT-proj-alpha', 's2', 'agent', 'engineer', 'fix the bug', 'tm-alpha', '$ROOT/t/alpha-agent.jsonl', NULL);
INSERT INTO files VALUES (3, '$ROOT/t/beta.jsonl', '$ENCROOT-proj-beta', 's3', 'main', '', '', 'tm-beta', '$ROOT/t/beta.jsonl', NULL);
INSERT INTO files VALUES (4, '$ROOT/t/gamma.jsonl', '$ENCROOT-proj-gamma', 's4', 'main', '', '', '', '$ROOT/t/gamma.jsonl', NULL);
INSERT INTO files VALUES (5, '$ROOT/t/delta.jsonl', '$ENCROOT-proj-delta', 's5', 'main', '', '', 'tm-delta', '$ROOT/t/delta.jsonl', NULL);
INSERT INTO files VALUES (6, '$ROOT/t/gamma2.jsonl', '$ENCROOT-proj-gamma', 's6', 'main', '', '', 'tm-gamma', '', NULL);
"""
MSG = "INSERT INTO msgs (msg_id, file_id, task_id, col, ts, out_tokens, src, in_tokens, cache_read, cache_write, ing) VALUES "
MSGS_SQL = "\n".join(MSG + v + ";" for v in [
    "('m01', 1, '{AR}-Tgk', '{AR}-Tgk', 1764690000.5, 120, 's', 10, 1000, 5, 1764690001.0)",
    "('m02', 2, '{AR}-Tgk', '{AR}-Tgk', 1764695000.25, 300, 's', 0, 0, 0, 1764695001.0)",
    "('m03', 2, 'qa-Tab', '{AR}-Tgk', 1764696000.75, 40, 's', 1, 0, 0, 1764696001.0)",
    "('m04', 3, '(no task id)', 'Ggz:unassigned', 1764697000.5, 55, 's', 0, 0, 0, 1764697001.0)",
    "('m05', 3, '{AR}-Tgm', '{AR}-Tgm', 1764698000.5, 70, 's', 0, 0, 0, 1764698001.0)",
    "('m06', 5, '{AR}-Tzz', '{AR}-Tzz', 1764698500.5, 90, 's', 0, 0, 0, 1764698501.0)",
    "('m07', 4, '(no task id)', NULL, 1764699000.5, 11, 's', 2, 0, 0, 1764699501.0)",
    "('m08', 6, '(no task id)', NULL, 1764699100.5, 12, 's', 0, 0, 0, 1764699601.0)",
    "('m09', 3, '(no task id)', NULL, 1764699200.5, 13, 's', 0, 0, 0, 1764699701.0)",
    "('m10', 1, '{AR}-Tgk', '{AR}-Tgk', 1764000000.5, 5, 's', 0, 0, 0, 1764000001.0)",
    "('m11', 2, 'qa-Tab', 'Gq2:unassigned', 1764699300.25, 7, 's', 0, 0, 0, 1764699801.0)",
    "('m12', 3, '{AR}-Tgk', '{AR}-Tgk', 1764699400.125, 0, 's', 0, 0, 0, 1764699851.0)",
    "('m13', 3, '(no task id)', '', 1764699500.5, 3, 's', 4, 0, 0, 1764699900.0)",
])
DB_SQL = SCHEMA + FILES_SQL + MSGS_SQL
IL_STATE = {"tasks": [
    {"id": AR + "-Tgk", "title": "first task for tm-alpha and tm-x", "status": "open", "to": "tm-alpha", "goal": AR + "-Ggz"},
    {"id": AR + "-Tgm", "title": "factory run " + "f" * 100, "status": "running", "note": "tm-beta runs it"},
    {"id": AR + "-Tgn", "title": "no open event", "status": "open", "goal": "Gq2"},
    {"id": AR + "-Tzz", "title": "closed one", "status": "done"},
    {"id": AR + "-Tgp", "title": "parked", "status": "parked"}, "junk", {"status": "open"}]}
IL_LOG = "\n".join(json.dumps(e) for e in [
    {"t": "2025-11-20T10:00Z", "id": AR + "-Tgk", "ev": "open"},
    {"t": "2025-11-21T10:00:00Z", "id": AR + "-Tgm", "ev": "open", "note": "factory"},
    {"t": "2025-11-22T10:00Z", "id": AR + "-Tzz", "ev": "open"},
    {"t": "2025-11-23T10:00Z", "id": AR + "-Tzz", "ev": "done"},
    {"t": "bad", "id": AR + "-Tgn", "ev": "open"},
]) + "\nnot json\n"
T_ITEMS = [
    {"id": "T01", "data": {"kind": "task", "status": "open", "title": "drive " + AR + "-Tgm", "created": "2025-11-20T10:00Z",
                           "session": "tm-beta", "progress": {"pct": 40},
                           "factory": {"last_run_at": "2025-12-02T10:00:00Z", "next_due": "2025-12-03T10:00:00Z"}}},
    {"id": "T02", "data": {"status": "open", "summary": "see " + AR + "-Tgk", "created": "2025-11-21T10:00Z",
                           "progress": {"pct": 55.5}}},
    {"id": "T03", "data": {"kind": "task", "status": "open", "title": "also " + AR + "-Tgk", "created": "2025-11-22T10:00Z",
                           "progress": {"pct": 99}, "factory": {"last_run_at": ""}}},
    {"id": "T04", "data": {"kind": "task", "status": "done", "title": AR + "-Tgn"}},
    {"id": "D01", "data": {"kind": "task", "status": "open", "title": AR + "-Tgn"}},
]
T_GOALS = [{"id": "Ggz", "data": {"title": "Goal zed " + "z" * 80, "sessions": ["tm-beta"]}}]
T_SESSIONS = [{"id": "S01", "data": {"name": "tm-beta", "goal": "Ggz"}}]
RELAUNCH = "\n".join([
    "2025-12-01T10:00Z tm-alpha rc: https://claude.ai/code/session_OLD1",
    "2025-12-02T10:00Z tm-alpha rc: https://claude.ai/code/session_NEW2 (relaunch)",
    "tm-beta rc: https://claude.ai/code/session_B3",
    "no url here",
    " rc: https://claude.ai/code/session_NONAME",
]) + "\n"
TASK_FILES = {
    "tasks.db": {"sql": DB_SQL},
    "il/.trusty-mpm/datg/state.json": sj(IL_STATE),
    "il/.trusty-mpm/datg/log-2025-11.jsonl": IL_LOG,
    "repos/acme/qa/.trusty-mpm/datg/state.json": sj({"tasks": [{"id": "qa-Tab", "title": "qa task title", "status": "open"}]}),
    "repos/acme/qa/.trusty-mpm/datg/log.jsonl": json.dumps({"t": "2025-12-01T10:00Z", "id": "qa-Tab", "ev": "open"}) + "\n",
    "inbox/relaunch.log": RELAUNCH,
    "arch/README": "x",
}
TASK_CALL = {"kind": "build", "store": {"items": T_ITEMS, "goals": T_GOALS, "sessions": T_SESSIONS},
             "il_dir": "$ROOT/il", "inbox": "$ROOT/inbox", "db": "$ROOT/tasks.db", "repos_root": "$ROOT/repos",
             "architect_root": "$ROOT/arch", "days": 7}
STREAM_SQL = SCHEMA + FILES_SQL + "\n".join(MSG + v + ";" for v in [
    "('s01', 1, 'x', '{AR}-Tgk', 1764699500.5, 10, 's', 1, 2, 3, 1764699600.5)",
    "('s02', 1, 'x', 'Ggz:unassigned', 1764699600.5, 0, 's', 5, 0, 0, 1764699700.5)",
    "('s03', 1, 'x', NULL, 1764699700.5, 7, 's', 0, 0, 0, 1764699800.5)",
    "('s04', 1, 'x', '{AR}-Tnn', 1764699800.5, 8, 's', 0, 0, 0, 1764699800.5)",
    "('s05', 1, 'x', '{AR}-Tgk', 1764690000.5, 9, 's', 9, 0, 0, 1764699900.5)",
    "('s06', 1, 'x', '{AR}-Tgk', 1764699900.5, 4, 's', 0, 0, 0, 1764699000.5)",
])
LIMIT_SQL = SCHEMA + FILES_SQL + (
    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 401) "
    "INSERT INTO msgs (msg_id, file_id, task_id, col, ts, out_tokens, src, ing) "
    "SELECT printf('m%04d', i), 1, 'x', NULL, 1764699950.5, i, 's', 1764699000.0 + i FROM n;")
STREAM_CALL = {"kind": "stream", "store": {"items": T_ITEMS}, "il_dir": "$ROOT/il", "db": "$ROOT/tasks.db",
               "repos_root": "$ROOT/repos", "architect_root": "$ROOT/arch", "since": 1764699550.5}
STREAM_FILES = {"tasks.db": {"sql": STREAM_SQL}, "il/.trusty-mpm/datg/state.json": sj(IL_STATE)}
PAIRS = [[{}, NOW], [{"last_run_at": ""}, NOW], [{"last_run_at": "2025-12-02T10:00:00Z"}, NOW],
         [{"last_run_at": "x", "next_due": "2025-12-02T18:26:40Z"}, NOW],
         [{"last_run_at": "x", "next_due": "2025-12-02T18:26:40Z"}, 1764700000.0],
         [{"last_run_at": "x", "next_due": "2025-12-02T18:26:40.500000Z"}, NOW],
         [{"last_run_at": "x", "next_due": "2025-12-01T00:00:00Z"}, NOW],
         [{"last_run_at": "x", "next_due": "tomorrow"}, NOW], [{"last_run_at": "x", "next_due": 5}, NOW],
         [{"last_run_at": 1, "next_due": "2026-01-01T00:00:00Z"}, NOW]]
TASKS = [
    {"name": "main", "files": TASK_FILES, "call": TASK_CALL},
    {"name": "days-zero", "files": TASK_FILES, "call": dict(TASK_CALL, days=0)},
    {"name": "days-large", "files": TASK_FILES, "call": dict(TASK_CALL, days=999)},
    {"name": "no-database-store-error", "files": {k: v for k, v in TASK_FILES.items() if k != "tasks.db"},
     "call": dict(TASK_CALL, store={"items": "error", "goals": "error", "sessions": "error"})},
    {"name": "empty-inbox-missing-transcripts", "files": dict(
        {k: v for k, v in TASK_FILES.items() if k != "inbox/relaunch.log"}, inbox={"dir": True}), "call": TASK_CALL},
    {"name": "empty-database", "files": dict(TASK_FILES, **{"tasks.db": ""}), "call": TASK_CALL},
    {"name": "corrupt-database", "files": dict(TASK_FILES, **{"tasks.db": "garbage " * 64}), "call": TASK_CALL},
    {"name": "state-not-an-object", "files": dict(TASK_FILES, **{"il/.trusty-mpm/datg/state.json": "[1]"}),
     "call": TASK_CALL},
    {"name": "state-corrupt", "files": dict(TASK_FILES, **{"il/.trusty-mpm/datg/state.json": "{bad"}),
     "call": TASK_CALL},
    {"name": "stream-no-since", "files": STREAM_FILES, "call": dict(STREAM_CALL, since=None)},
    {"name": "stream-since", "files": STREAM_FILES, "call": STREAM_CALL},
    {"name": "stream-since-in-future", "files": STREAM_FILES, "call": dict(STREAM_CALL, since=1764703600.25)},
    {"name": "stream-no-database", "files": {}, "call": dict(STREAM_CALL, db="$ROOT/none.db")},
    {"name": "stream-limit", "files": {"tasks.db": {"sql": LIMIT_SQL}}, "call": dict(STREAM_CALL, since=0.5)},
    {"name": "stream-no-ing-column", "files": {"tasks.db": {"sql": SCHEMA.replace(", ing REAL NOT NULL DEFAULT 0", "")}},
     "call": STREAM_CALL},
    {"name": "stream-empty-database", "files": {"tasks.db": ""}, "call": STREAM_CALL},
    {"name": "stream-corrupt-database", "files": {"tasks.db": "garbage " * 64}, "call": STREAM_CALL},
    {"name": "window-pct", "files": {}, "call": {"kind": "window_pct", "pairs": PAIRS}},
]
