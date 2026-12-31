"""Consolidated Intent Ledger view (Df7): dashboard_il.aggregate and GET /api/il.

Covers: aggregation over fixture datg stores (the Architect plus two sessions, one legacy and one per-PM directory),
de-duplication of a project reached by both the schedule and the project allowlist, the JSON shape, a missing or corrupt
state.json as a per-session error row (#14005: also the `tm dbatg` store, and a session with a ledger in both stores) (endpoint stays 200), the endpoint refusing non-GET and a bad Host, session mode
not exposing the endpoint, the aggregator never writing, the page carrying the section gated to the architect, and an
unscheduled Architect row named by ARCHITECT_SESSION (default tm-architect).
Run: python3 -m unittest scripts/test_dashboard_il.py
Test: scripts/test_dashboard_il.py
"""
import json
import os
import re
import sys
import tempfile
import threading
import unittest
from unittest import mock
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
# #10161: the shipped layout keeps the modules in ../scripts, the tests in tests/.
SCRIPTS = os.path.join(os.path.dirname(HERE), "scripts")
sys.path.insert(0, SCRIPTS)
import dashboard_il as dil  # noqa: E402
import dashboard_store as ds  # noqa: E402
from test_dashboard_store import ServerCase, serve  # noqa: E402

NOW = 1792570300 + 600
PAGE = serve.PAGE


def state(code, tasks=(), items=(), goals=(), written=1792570300):
    return {"code": code, "v": 7, "config": {}, "goals": list(goals), "items": list(items), "tasks": list(tasks), "next": {},
            "session": {"written_at": "2026-10-21T08:11Z", "written_epoch": written, "task": f"{code} task", "next": f"{code} next"}}


def goal(code, n, status="active"):
    return {"id": f"{code}-G{n:02x}", "rank": n, "title": f"goal {n}", "finish": "f", "status": status, "maps": ""}


def task(code, n, status="open"):
    return {"id": f"{code}-T{n:02x}", "goal": f"{code}-G01", "title": f"task {n}", "status": status, "to": "", "outcome": ""}


def item(code, n, status="open", kind="question"):
    return {"id": f"{code}-D{n:02x}", "kind": kind, "status": status, "goal": f"{code}-G01", "title": f"item {n}",
            "opts": [], "answer": "yes" if status == "answered" else "", "outcome": "", "esc": None}


def put(project, st, sub=None, store="datg"):
    d = os.path.join(project, ".trusty-mpm", store, *([sub] if sub else []))
    os.makedirs(d, exist_ok=True)
    p = os.path.join(d, "state.json")
    with open(p, "w") as f:
        f.write(st if isinstance(st, str) else json.dumps(st))
    return p


class Fixture(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        t = self._tmp.name
        self.arch, self.a, self.b, self.c = (os.path.join(t, n) for n in ("il", "alpha", "beta", "gamma"))
        for d in (self.arch, self.a, self.b, self.c):
            os.makedirs(d)
        put(self.arch, state("ar", [task("ar", 1), task("ar", 2, "running"), task("ar", 3, "done")], [item("ar", 1)], [goal("ar", 1)]))
        put(self.a, state("al", [task("al", 1)], [item("al", 1), item("al", 2, "answered"), item("al", 3, "done")], [goal("al", 1), goal("al", 2)]))
        put(self.b, state("be", [], [], [goal("be", 1)]), sub="tm-beta")      # per-PM directory
        self.sched = os.path.join(t, "il-schedule.json")
        self.write_sched([{"name": "tm-architect", "project": self.arch, "code": "ar"},
                          {"name": "tm-alpha", "project": self.a, "code": "al"}])
        self.projects = {"alpha-proj": self.a, "beta-proj": self.b}

    def write_sched(self, sessions):
        with open(self.sched, "w") as f:
            json.dump({"sessions": sessions}, f)

    def agg(self, now=NOW):
        return dil.aggregate(self.projects, self.sched, self.arch, now)


class TestAggregate(Fixture):
    def test_architect_first_then_sessions_by_name_without_duplicates(self):
        names = [s["session"] for s in self.agg()["sessions"]]
        self.assertEqual(names, ["tm-architect", "tm-alpha", "tm-beta"])   # alpha reached by schedule and allowlist: one row

    def test_unscheduled_architect_row_takes_its_name_from_architect_session(self):
        # #10161: the session name is not built in; with no schedule entry for the Architect it comes from the env
        self.write_sched([{"name": "tm-alpha", "project": self.a, "code": "al"}])
        with mock.patch.dict(os.environ, {"ARCHITECT_SESSION": "tm-boss"}):
            names = [s["session"] for s in self.agg()["sessions"]]
        self.assertEqual(names, ["tm-boss", "tm-alpha", "tm-beta"])
        with mock.patch.dict(os.environ, {"ARCHITECT_SESSION": ""}):
            self.assertEqual(self.agg()["sessions"][0]["session"], "tm-architect")   # unset or blank: the default

    def test_row_carries_goals_open_work_and_session_tags(self):
        rows = {s["session"]: s for s in self.agg()["sessions"]}
        a = rows["tm-alpha"]
        self.assertEqual((a["code"], a["architect"], a["error"], a["v"]), ("al", False, None, 7))
        self.assertEqual([g["id"] for g in a["goals"]], ["al-G01", "al-G02"])
        self.assertEqual([i["id"] for i in a["items"]], ["al-D01", "al-D02"])           # done item omitted
        self.assertEqual([i["status"] for i in a["items"]], ["open", "answered"])
        self.assertEqual(a["counts"], {"goals": 2, "items_open": 1, "items_answered": 1, "tasks_open": 1, "tasks_running": 0})
        for x in a["goals"] + a["items"] + a["tasks"]:
            self.assertEqual(x["session"], "tm-alpha")
        r = rows["tm-architect"]
        self.assertTrue(r["architect"])
        self.assertEqual([t["status"] for t in r["tasks"]], ["open", "running"])      # done task omitted

    def test_freshness_and_stale_flag(self):
        s = {x["session"]: x for x in self.agg()["sessions"]}["tm-alpha"]
        self.assertEqual((s["age_s"], s["stale"], s["written_at"]), (600, False, "2026-10-21T08:11Z"))
        old = {x["session"]: x for x in self.agg(now=1792570300 + 3 * 86400)["sessions"]}["tm-alpha"]
        self.assertTrue(old["stale"])

    def test_per_pm_directory_gets_its_directory_name(self):
        b = {x["session"]: x for x in self.agg()["sessions"]}["tm-beta"]
        self.assertEqual((b["code"], b["error"]), ("be", None))

    def test_totals(self):
        self.assertEqual(self.agg()["totals"], {"sessions": 3, "errors": 0, "items_open": 2, "items_answered": 1,
                                                "tasks_open": 2, "tasks_running": 1})

    def test_corrupt_missing_and_misshaped_state_are_error_rows(self):
        put(self.a, "{not json")
        put(self.c, {"goals": "x"})
        self.write_sched([{"name": "tm-alpha", "project": self.a, "code": "al"}, {"name": "tm-gamma", "project": self.c, "code": "ga"},
                          {"name": "tm-ghost", "project": os.path.join(self._tmp.name, "nowhere"), "code": "gh"}])
        agg = self.agg()
        rows = {s["session"]: s for s in agg["sessions"]}
        self.assertIn("unreadable", rows["tm-alpha"]["error"])
        self.assertIn("bad shape", rows["tm-gamma"]["error"])
        self.assertIn("missing", rows["tm-ghost"]["error"])
        self.assertEqual(rows["tm-ghost"]["goals"], [])
        self.assertEqual(rows["tm-beta"]["error"], None)           # healthy neighbours unaffected
        self.assertEqual(agg["totals"]["errors"], 3)

    def test_missing_schedule_file_still_lists_architect_and_roots(self):
        agg = dil.aggregate(self.projects, os.path.join(self._tmp.name, "none.json"), self.arch, NOW)
        self.assertEqual([s["session"] for s in agg["sessions"]], ["tm-architect", "alpha-proj", "tm-beta"])

    def test_aggregate_writes_nothing(self):
        def snap():
            return sorted((os.path.join(d, f), os.path.getmtime(os.path.join(d, f)), os.path.getsize(os.path.join(d, f)))
                          for d, _, fs in os.walk(self._tmp.name) for f in fs)
        before = snap()
        self.agg()
        self.assertEqual(snap(), before)


def dbatg_state(code, **kw):
    """A ledger as `tm dbatg init` writes it: `schema` first, no `session` until the first session record."""
    st = {"schema": 1, **state(code, **kw), "v": 0}
    del st["session"]
    return st


class TestDbatgStore(Fixture):
    """#14005: the ledgers `tm dbatg` keeps under .trusty-mpm/dbatg/<session>/."""

    def rows(self):
        out = {}
        for s in self.agg()["sessions"]:
            self.assertNotIn(s["session"], out)      # one row per session
            out[s["session"]] = s
        return out

    def test_a_folder_that_holds_only_a_lock_is_no_ledger(self):
        for name, files in (("tm-locked", [".lock"]), ("tm-empty", []), ("tm-half", [".lock", "state.json.tmp"])):
            d = os.path.join(self.b, ".trusty-mpm", "dbatg", name)
            os.makedirs(d)
            for f in files:
                open(os.path.join(d, f), "w").close()
        view = dil.aggregate(self.projects, self.sched, self.arch, NOW)
        got = {r["session"]: r["error"] for r in view["sessions"] if r["session"] in ("tm-locked", "tm-empty", "tm-half")}
        self.assertEqual(got, {"tm-empty": "state.json missing", "tm-half": "state.json missing"})

    @unittest.skipIf(not hasattr(os, "geteuid") or os.geteuid() == 0, "mode 000 stops no read for root")
    def test_a_folder_that_cannot_be_read_says_so_and_is_no_lock_only_folder(self):
        d = os.path.join(self.b, ".trusty-mpm", "dbatg", "tm-shut")
        os.makedirs(d)
        open(os.path.join(d, ".lock"), "w").close()
        os.chmod(d, 0)
        self.addCleanup(os.chmod, d, 0o700)
        view = dil.aggregate(self.projects, self.sched, self.arch, NOW)
        got = [r["error"] for r in view["sessions"] if r["session"] == "tm-shut"]
        self.assertEqual(got, ["state.json unreadable: PermissionError"])

    def test_a_dbatg_ledger_is_a_row_whatever_names_its_project(self):
        put(self.arch, dbatg_state("ax"), "tm-arch-two", "dbatg")
        put(self.b, dbatg_state("bx", goals=[goal("bx", 1)], tasks=[task("bx", 1)]), "tm-beta-two", "dbatg")
        put(self.c, dbatg_state("gx"), "tm-gamma", "dbatg")
        self.write_sched([{"name": "tm-gamma", "project": self.c, "code": "gx"}])   # scheduled, dbatg only: not "missing"
        rows = self.rows()
        self.assertTrue(rows["tm-arch-two"]["architect"])
        b = rows["tm-beta-two"]
        self.assertEqual((b["store"], b["schema"], b["code"], b["error"], b["v"]), ("dbatg", 1, "bx", None, 0))
        self.assertEqual([g["id"] for g in b["goals"]], ["bx-G01"])
        self.assertEqual((b["written_at"], b["age_s"], b["stale"]), ("", None, False))   # no session record yet
        self.assertEqual((rows["tm-gamma"]["store"], rows["tm-gamma"]["error"]), ("dbatg", None))
        self.assertEqual(rows["tm-beta"]["store"], "datg")

    def test_a_session_in_both_stores_is_one_row_from_dbatg_that_names_the_other(self):
        old = put(self.b, state("be", goals=[goal("be", 1)]), "tm-beta")
        put(self.b, dbatg_state("bn", goals=[goal("bn", 1)]), "tm-beta", "dbatg")
        r = self.rows()["tm-beta"]
        self.assertEqual((r["store"], r["code"], [g["id"] for g in r["goals"]]), ("dbatg", "bn", ["bn-G01"]))
        self.assertEqual(r["other_ledgers"], [{"store": "datg", "state_path": old, "written_at": "2026-10-21T08:11Z", "error": None}])

    def test_dbatg_also_outranks_the_legacy_single_file(self):
        put(self.a, dbatg_state("an"), "tm-alpha", "dbatg")
        r = self.rows()["tm-alpha"]
        self.assertEqual((r["store"], [o["store"] for o in r["other_ledgers"]]), ("dbatg", ["datg"]))

    def test_an_unreadable_dbatg_ledger_is_an_error_not_a_fallback(self):
        text = json.dumps(dbatg_state("bn"))
        for bad, want in ((text[:40], "unreadable"), ("[]", "bad shape"), (json.dumps(dict(dbatg_state("bn"), schema="1")), "bad shape"),
                          (json.dumps(dict(dbatg_state("bn"), schema=2)), "schema 2"), (" " * (dil.MAX_STATE + 1), "too large")):
            put(self.b, bad, "tm-beta", "dbatg")
            r = self.rows()["tm-beta"]
            self.assertIn(want, r["error"] or "")
            self.assertEqual((r["goals"], [o["store"] for o in r["other_ledgers"]]), ([], ["datg"]))

    def test_a_dbatg_directory_without_state_json(self):
        for sub in ("tm-beta", "tm-lost"):
            os.makedirs(os.path.join(self.b, ".trusty-mpm", "dbatg", sub))
        rows = self.rows()
        self.assertIn("missing", rows["tm-lost"]["error"])
        self.assertEqual((rows["tm-beta"]["store"], rows["tm-beta"]["error"]), ("datg", None))   # the ledger that exists counts
        self.assertIn("missing", rows["tm-beta"]["other_ledgers"][0]["error"])

    def test_a_dbatg_root_that_cannot_be_listed_is_an_error_row(self):
        os.makedirs(os.path.join(self.c, ".trusty-mpm"))
        with open(os.path.join(self.c, ".trusty-mpm", "dbatg"), "w") as f:
            f.write("a file where the directory belongs")
        self.projects["gamma-proj"] = self.c
        self.assertIn("unreadable", self.rows()["gamma-proj"]["error"])

    def test_a_uuid_folder_and_the_old_single_file_are_marked_unnamed(self):
        put(self.b, dbatg_state("bu"), "0a1b2c3d-1111-4222-8333-0123456789ab", "dbatg")
        rows = self.rows()
        self.assertEqual({n: r["unnamed"] for n, r in rows.items()},
                         {"tm-architect": True, "tm-alpha": True, "tm-beta": False, "0a1b2c3d-1111-4222-8333-0123456789ab": True})
        self.assertIsNone(rows["0a1b2c3d-1111-4222-8333-0123456789ab"]["error"])

    def test_the_architect_s_main_ledger_is_its_own_name_s_readable_or_not(self):
        def main():
            return [(r["session"], bool(r["error"]), r["absent"]) for r in self.agg()["sessions"] if r["main"]]
        put(self.arch, dbatg_state("ax"), "tm-arch-two", "dbatg")
        self.assertEqual(main(), [("tm-architect", False, False)])
        os.remove(os.path.join(self.arch, ".trusty-mpm", "datg", "state.json"))
        self.assertEqual(main(), [("tm-arch-two", False, False)])           # its own is gone: the readable one
        put(self.arch, "{cut", "tm-architect", "dbatg")
        self.assertEqual(main(), [("tm-architect", True, False)])           # damaged: never replaced by another

    def test_an_architect_without_any_ledger_store_is_absent_and_a_lost_file_is_not(self):
        path = os.path.join(self.arch, ".trusty-mpm", "datg", "state.json")
        os.remove(path)
        row = self.agg()["sessions"][0]
        self.assertEqual((row["architect"], row["main"], row["absent"], row["error"]), (True, True, False, "state.json missing"))
        os.rmdir(os.path.dirname(path))
        self.assertTrue(self.agg()["sessions"][0]["absent"])

    def test_a_goal_carries_its_maps_field(self):
        put(self.b, dbatg_state("bn", goals=[dict(goal("bn", 1), maps=" G0b ")]), "tm-beta", "dbatg")
        self.assertEqual(self.rows()["tm-beta"]["goals"][0]["maps"], "G0b")

    def test_the_other_readers_of_discover_still_get_datg_alone(self):
        put(self.b, dbatg_state("bn"), "tm-beta", "dbatg")
        self.assertEqual({m["store"] for m in dil.discover(self.projects, self.sched, self.arch)}, {"datg"})


class TestEndpoint(ServerCase):
    def setUp(self):
        super().setUp()
        self.fx = Fixture("setUp")
        self.fx.setUp()
        self.addCleanup(self.fx._tmp.cleanup)
        self.srv.il_schedule, self.srv.architect_il = self.fx.sched, self.fx.arch
        self.srv.projects = lambda: self.fx.projects

    def test_shape_and_read_only(self):
        status, body = self.call("GET", "/api/il")
        self.assertEqual(status, 200)
        j = json.loads(body)
        self.assertEqual(set(j), {"generated_at", "totals", "sessions", "daily_check"})
        self.assertEqual((j["daily_check"]["status"], j["daily_check"]["age_s"]), ("never", None))
        self.assertEqual([s["session"] for s in j["sessions"]], ["tm-architect", "tm-alpha", "tm-beta"])
        self.assertTrue({"session", "code", "architect", "error", "written_at", "age_s", "goals", "items", "tasks", "counts"} <= set(j["sessions"][0]))
        for m in ("POST", "PUT", "DELETE"):
            self.assertEqual(self.call(m, "/api/il", body={})[0], 405)

    def test_corrupt_state_is_a_row_not_a_500(self):
        put(self.fx.a, "\x00garbage")
        status, body = self.call("GET", "/api/il")
        self.assertEqual(status, 200)
        row = {s["session"]: s for s in json.loads(body)["sessions"]}["tm-alpha"]
        self.assertTrue(row["error"])

    def test_host_check_applies(self):
        status, _ = self.call("GET", "/api/il", headers={"Host": "evil.example:7890"})
        self.assertEqual(status, 403)


class TestSessionMode(unittest.TestCase):
    def test_session_mode_does_not_expose_the_endpoint(self):
        with tempfile.TemporaryDirectory() as tmp:
            srv = serve.DashboardServer(0, ds.Store(os.path.join(tmp, "s")), PAGE, config=serve.session_config("t", "b/"),
                                        projects={}, il_schedule=os.path.join(tmp, "x.json"), architect_il=tmp)
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            self.addCleanup(srv.server_close)
            self.addCleanup(srv.shutdown)
            with self.assertRaises(urllib.error.HTTPError) as cm:
                urllib.request.urlopen(f"http://127.0.0.1:{srv.server_address[1]}/api/il", timeout=5)
            self.assertEqual(cm.exception.code, 404)


class TestPage(unittest.TestCase):
    def setUp(self):
        with open(PAGE, encoding="utf-8") as f:
            self.html = f.read()

    def test_section_is_architect_only(self):
        self.assertRegex(self.html, r'<details class="sec" id="sec-il" data-arch-only data-cat="sessions" data-sub="ledgers">')
        self.assertIn('html[data-mode="session"] [data-arch-only] { display: none !important; }', self.html)

    def test_script_skips_session_mode_and_fetches_the_endpoint(self):
        block = self.html[self.html.index("BEGIN ilLedgers"):self.html.index("END ilLedgers")]
        self.assertRegex(block, r'getAttribute\("data-mode"\) === "session"\) return')
        self.assertIn('"/api/il"', block)
        self.assertEqual(re.findall(r'\.open\("(\w+)"', block), ["GET"])           # read-only: no write verbs


if __name__ == "__main__":
    unittest.main()
