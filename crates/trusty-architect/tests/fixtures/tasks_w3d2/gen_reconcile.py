"""Goldens for the W3d2 task reconcile port (#12293).

Builds a synthetic tasks.db from SQL (stored in the output so the Rust test builds the same file with the host
sqlite3) and an IL ledger, then runs task_reconcile on them.
Usage: python3 -I -B gen_reconcile.py <architect>/scripts > reconcile.json
"""
import json
import os
import sqlite3
import sys
import tempfile

sys.path.insert(0, sys.argv[1])
import datg  # noqa: E402
import task_reconcile as tr  # noqa: E402

SQL = """CREATE TABLE msgs (id INTEGER PRIMARY KEY, col TEXT, task_id TEXT, model TEXT, in_tokens INTEGER, out_tokens INTEGER,
 cache_read INTEGER, cache_write INTEGER);
INSERT INTO msgs (col, task_id, model, in_tokens, out_tokens, cache_read, cache_write) VALUES
 ('zyx-T01', NULL, 'claude-opus-4-7', 1200, 300, 5000, 100),
 ('zyx-T01', NULL, 'claude-opus-4-7', 800, 200, 0, 0),
 (NULL, 'zyx-T01', 'claude-sonnet-5', 400, 100, 10, 0),
 ('zyx-T02', NULL, 'claude-sonnet-5', 2500, 1500, 0, 0),
 ('zyx-T03', NULL, NULL, 999, 1, 0, 0),
 ('zyx-T03', NULL, '', 1, 1, 0, 0),
 ('zyx-T04', NULL, 'claude-opus-4-7', 100000, 20000, 0, 500),
 ('zyx-T05', NULL, 'claude-sonnet-5', 3000, 500, 0, 0),
 (NULL, NULL, 'claude-haiku-4-5', 50, 5, 1, 1),
 (NULL, NULL, NULL, 7, 3, 0, 0),
 ('x''y', NULL, 'm''q', 1, 2, 3, 4);
"""
TASKS = [
    {"id": "zyx-T01", "status": "open", "title": "a", "goal": "zyx-G01", "est_in": 2000, "est_out": 300},
    {"id": "zyx-T02", "status": "running", "title": "b", "goal": "zyx-G01", "est_in": 3000},
    {"id": "zyx-T03", "status": "open", "title": "c", "goal": "zyx-G02", "act_in": 1000, "act_out": 2},
    {"id": "zyx-T04", "status": "done", "title": "d", "goal": "zyx-G01", "est_in": 80000, "est_out": 10000},
    {"id": "zyx-T05", "status": "open", "title": "e", "goal": "", "act_in": 3000, "act_out": 400},
    {"id": "zyx-T06", "status": "open", "title": "f", "goal": "zyx-G02"},
    {"id": "zyx-T07", "status": "open", "title": "g", "goal": "zyx-G01", "est_in": 0},
]
NOW = 1795176000.0
STATE = {"code": "zyx", "v": 3, "next": {"T": "08", "G": "03"},
         "goals": [{"id": "zyx-G01", "status": "active", "title": "G one", "rank": 1}, {"id": "zyx-G02", "status": "active", "title": "G two", "rank": 2}],
         "items": [], "tasks": TASKS}

with tempfile.TemporaryDirectory() as d:
    db = os.path.join(d, "tasks.db")
    c = sqlite3.connect(db)
    c.executescript(SQL)
    c.commit()
    c.close()
    conn = tr.open_ro(db)
    out = {"sql": SQL, "now": NOW, "state": STATE,
           "show": [tr.reconcile(conn, t) for t in TASKS] + [tr.reconcile(conn, {"id": "zyx-T99"})],
           "show_text": json.dumps(tr.reconcile(conn, TASKS[0]), indent=1),
           "unattributed": json.dumps(tr.unattributed(conn), indent=1),
           "rollup": tr.rollup(conn, TASKS),
           "rollup_text": "\n".join(
               "%s %s: %d tasks, median in %s out %s, ratio in %s out %s" % (r["goal"], r["model"], r["tasks"], tr._k(r["median_in"]),
                                                                          tr._k(r["median_out"]), r["median_ratio_in"], r["median_ratio_out"])
               for r in tr.rollup(conn, TASKS)),
           "labels": {t["id"]: tr.models_label(tr.actual(conn, t["id"])["by_model"]) for t in TASKS},
           "ks": {str(n): tr._k(n) for n in (0, 999, 1000, 1499, 1500, 2500, 3500, 123456)},
           "plan": [list(p) for p in tr.plan_push(conn, [t for t in TASKS if t["status"] in datg.ACTIVE],
                                                  {"zyx-T02": NOW - 100, "zyx-T01": NOW - 400}, NOW)]}
    proj = os.path.join(d, "il")
    os.makedirs(os.path.join(proj, ".trusty-mpm", "datg"))
    with open(os.path.join(proj, ".trusty-mpm", "datg", "state.json"), "w", encoding="utf-8") as f:
        json.dump(STATE, f)
    state_path = os.path.join(d, "push.json")
    with open(state_path, "w", encoding="utf-8") as f:
        json.dump({"zyx-T02": NOW - 100}, f)
    os.environ.pop("DATG_STATE_DIR", None)
    pushed = tr.push(proj, conn, False, state_path, NOW)
    out["push"] = [[t, b] for t, b in pushed]
    out["push_state"] = open(state_path, encoding="utf-8").read()
    after = datg.load_state(proj)["tasks"]
    out["after"] = {t["id"]: {k: t.get(k) for k in ("act_in", "act_out", "act_models")} for t in after}
    out["push_again"] = [[t, b] for t, b in tr.push(proj, conn, False, state_path, NOW + 1000)]
print(json.dumps(out, indent=1))
