"""Live view: the git worktrees of each session's repository (dashboard_fleet.parse_worktrees, pane_cwds, collect_worktrees).

Covers: the `git worktree list --porcelain` parser (main, linked, detached HEAD, bare, locked and prunable entries, empty text), the
pane cwd read, the current-worktree marker (deepest match when worktrees nest), the non-git and git-failure cases (no rows, no raise,
one stderr line for a real failure, none for "not a git repository"), the read-only rule (only `git worktree list --porcelain` runs),
the harness snapshot field, the page wiring, and one run against a real throwaway repository. Synthetic data only.
Test: tests/test_dashboard_worktrees.py
"""
import io
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.request
from contextlib import redirect_stderr
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(ROOT, "scripts"))
sys.path.insert(0, HERE)
import dashboard_fleet as fl  # noqa: E402
import dashboard_harness as dh  # noqa: E402
import dashboard_harness_base as dh_base  # noqa: E402
import dashboard_projects as dp  # noqa: E402
import dashboard_store as ds  # noqa: E402
from test_dashboard_store import serve  # noqa: E402

LIVE = os.path.join(ROOT, "templates", "dashboard", "live.html")
INDEX = os.path.join(ROOT, "templates", "dashboard", "index.html")
ARCH = os.environ.get("ARCHITECT_SESSION") or "tm-architect"   # the Architect's own tmux session, never a fleet row

PORCELAIN = """worktree /srv/user/projects/app
HEAD 1111111111111111111111111111111111111111
branch refs/heads/main

worktree /srv/user/projects/app-feature-x
HEAD 2222222222222222222222222222222222222222
branch refs/heads/feature-x

worktree /srv/user/projects/app-scratch
HEAD 3333333333333333333333333333333333333333
detached

worktree /srv/user/projects/app.git
bare

worktree /srv/user/projects/app-gone
HEAD 4444444444444444444444444444444444444444
branch refs/heads/old-work
locked in use by another tool
prunable gitdir file points to non-existent location
"""


def setUpModule():
    """No test here asks the host's tmux: with an empty socket directory and no TMUX_SOCKET, server discovery finds nothing (#13273)."""
    tmp = tempfile.TemporaryDirectory()
    unittest.addModuleCleanup(tmp.cleanup)
    env = mock.patch.dict(os.environ, {"TMUX_TMPDIR": tmp.name, "TMUX_SOCKET": ""})
    env.start()
    unittest.addModuleCleanup(env.stop)


class Res:
    def __init__(self, rc=0, out="", err=""):
        self.returncode, self.stdout, self.stderr = rc, out, err


class TestParse(unittest.TestCase):
    def test_every_entry_kind(self):
        rows = fl.parse_worktrees(PORCELAIN)
        self.assertEqual([r["path"] for r in rows], ["/srv/user/projects/app", "/srv/user/projects/app-feature-x",
                                                     "/srv/user/projects/app-scratch", "/srv/user/projects/app.git",
                                                     "/srv/user/projects/app-gone"])
        main, linked, detached, bare, gone = rows
        self.assertEqual((main["branch"], main["detached"], main["head"][:7]), ("main", False, "1111111"))
        self.assertEqual((linked["branch"], linked["detached"]), ("feature-x", False))
        self.assertEqual((detached["branch"], detached["detached"], detached["head"][:7]), (None, True, "3333333"))
        self.assertEqual((bare["bare"], bare["branch"], bare["head"]), (True, None, ""))
        self.assertEqual((gone["locked"], gone["prunable"], gone["branch"]), (True, True, "old-work"))
        self.assertFalse(main["locked"] or main["prunable"] or main["bare"])

    def test_empty_and_garbage_give_no_rows(self):
        for text in ("", None, "\n\n", "HEAD abc\nbranch refs/heads/x\n"):
            self.assertEqual(fl.parse_worktrees(text), [])

    def test_a_path_with_spaces_is_kept_whole(self):
        rows = fl.parse_worktrees("worktree /srv/user/my projects/app\nHEAD 5555555555555555555555555555555555555555\nbranch refs/heads/a b\n")
        self.assertEqual(rows[0]["path"], "/srv/user/my projects/app")


class TestPaneCwds(unittest.TestCase):
    def test_active_pane_wins_else_first(self):
        out = "tm-a\t00\t/p/one\ntm-a\t11\t/p/two\ntm-a\t01\t/p/three\ntm-b\t00\t/p/b\ntm-b\t10\t/p/b2\nbad line\n"
        self.assertEqual(fl.pane_cwds(lambda *a, **k: Res(0, out)), {"tm-a": "/p/two", "tm-b": "/p/b"})

    def test_tmux_failure_is_empty(self):
        def missing(*a, **k):
            raise FileNotFoundError("tmux")
        self.assertEqual(fl.pane_cwds(missing), {})
        self.assertEqual(fl.pane_cwds(lambda *a, **k: Res(1, "", "no server running")), {})


def emit_bytes(raw):
    """A `run` stand-in that is a real subprocess printing `raw` (undecodable bytes included), so subprocess's own decoding is exercised."""
    code = "import sys; sys.stdout.buffer.write(%r)" % raw

    def run(cmd, **k):
        return subprocess.run([sys.executable, "-c", code], **k)
    return run


class TestUndecodableOutput(unittest.TestCase):
    """#12663: a non-UTF-8 path or branch used to raise UnicodeDecodeError (a ValueError) out of the snapshot build."""

    def setUp(self):
        fl._WT_LOGGED.clear()
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = os.path.realpath(self._tmp.name)

    def test_git_output_with_bad_bytes_gives_rows_not_an_exception(self):
        raw = b"worktree /p/caf\xe9\nHEAD " + b"d" * 40 + b"\nbranch refs/heads/b\xff\n"
        out = fl.collect_worktrees(["tm-a"], {"tm-a": self.dir}, {}, emit_bytes(raw))
        self.assertEqual(len(out["tm-a"]), 1)
        self.assertIn("�", out["tm-a"][0]["path"])
        self.assertIn("�", out["tm-a"][0]["branch"])

    def test_one_bad_session_does_not_break_the_others(self):
        other = os.path.join(self.dir, "x")
        os.makedirs(other)
        good = b"worktree " + other.encode() + b"\nHEAD " + b"e" * 40 + b"\nbranch refs/heads/main\n"
        bad = b"worktree /p/\xff\xfe\nHEAD " + b"f" * 40 + b"\nbranch refs/heads/main\n"
        runs = {self.dir: emit_bytes(bad), other: emit_bytes(good)}
        out = fl.collect_worktrees(["tm-a", "tm-b"], {"tm-a": self.dir, "tm-b": other}, {},
                                   lambda cmd, **k: runs[cmd[2]](cmd, **k))
        self.assertEqual(len(out["tm-a"]), 1)
        self.assertEqual([r["path"] for r in out["tm-b"]], [other])

    def test_pane_listing_with_a_bad_path_keeps_every_session(self):
        raw = b"tm-a\t11\t/p/caf\xe9\ntm-b\t11\t/p/b\n"
        out = fl.pane_cwds(emit_bytes(raw))
        self.assertEqual(set(out), {"tm-a", "tm-b"})
        self.assertEqual(out["tm-b"], "/p/b")


class TestCollect(unittest.TestCase):
    def setUp(self):
        fl._WT_LOGGED.clear()
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = os.path.realpath(self._tmp.name)

    def test_total_time_budget_skips_later_cwds_and_logs_once(self):
        dirs = []
        for i in range(4):
            d = os.path.join(self.dir, f"r{i}")
            os.makedirs(d)
            dirs.append(d)
        now, timeouts = [0.0], []

        def run(cmd, timeout=None, **k):   # a git that always hangs until its timeout
            timeouts.append(timeout)
            now[0] += timeout
            raise subprocess.TimeoutExpired(cmd, timeout)
        names = [f"tm-{i}" for i in range(4)]
        err = io.StringIO()
        with redirect_stderr(err):
            for _ in range(2):   # a standing failure must not repeat on the next round
                now[0], timeouts[:] = 0.0, []
                out = fl.collect_worktrees(names, dict(zip(names, dirs)), {}, run, budget_s=5, clock=lambda: now[0])
        self.assertEqual(timeouts, [3, 2])   # min(3, left): 3 s, then the 2 s that remain; the other two cwds are never asked
        self.assertEqual(out, {n: [] for n in names})
        self.assertTrue(out.partial)   # the skipped cwds are visible: a [] is not read as "no worktrees"
        self.assertEqual(err.getvalue().count("time budget spent"), 1, err.getvalue())

    def test_a_collection_inside_its_budget_is_not_partial(self):
        out = fl.collect_worktrees(["tm-a"], {"tm-a": self.dir}, {}, lambda *a, **k: Res(0, PORCELAIN))
        self.assertFalse(out.partial)

    def test_current_is_the_deepest_worktree_holding_the_cwd(self):
        outer, inner = self.dir, os.path.join(self.dir, ".claude", "worktrees", "feature-x")
        os.makedirs(os.path.join(inner, "src"))
        text = f"worktree {outer}\nHEAD {'a' * 40}\nbranch refs/heads/main\n\nworktree {inner}\nHEAD {'b' * 40}\nbranch refs/heads/feature-x\n"
        out = fl.collect_worktrees(["tm-a", "tm-b"], {"tm-a": os.path.join(inner, "src"), "tm-b": outer}, {}, lambda *a, **k: Res(0, text))
        self.assertEqual([(r["path"], r["current"]) for r in out["tm-a"]], [(outer, False), (inner, True)])
        self.assertEqual([(r["path"], r["current"]) for r in out["tm-b"]], [(outer, True), (inner, False)])
        self.assertEqual(out["tm-a"][0]["short"], "aaaaaaa")

    def test_recorded_path_is_used_when_there_is_no_pane(self):
        seen = []

        def run(cmd, **k):
            seen.append(cmd)
            return Res(0, f"worktree {self.dir}\nHEAD {'c' * 40}\nbranch refs/heads/main\n")
        out = fl.collect_worktrees(["tm-a", "tm-none"], {}, {"tm-a": self.dir}, run)
        self.assertTrue(out["tm-a"][0]["current"])
        self.assertEqual(out["tm-none"], [])
        self.assertEqual(len(seen), 1)

    def test_not_a_git_repo_shows_nothing_and_logs_nothing(self):
        err = io.StringIO()
        with redirect_stderr(err):
            out = fl.collect_worktrees(["tm-a"], {"tm-a": self.dir}, {}, lambda *a, **k: Res(128, "", "fatal: not a git repository (or any parent)"))
        self.assertEqual(out, {"tm-a": []})
        self.assertEqual(err.getvalue(), "")

    def test_git_failures_are_swallowed_per_session_and_logged_once(self):
        def run(cmd, **k):
            if cmd[2] == self.dir:
                raise FileNotFoundError("git")
            return Res(1, "", "fatal: detected dubious ownership")
        other = os.path.join(self.dir, "x")
        os.makedirs(other)
        err = io.StringIO()
        with redirect_stderr(err):
            for _ in range(3):   # the 4 s cache would repeat the same failure
                out = fl.collect_worktrees(["tm-a", "tm-b"], {"tm-a": self.dir, "tm-b": other}, {}, run)
        self.assertEqual(out, {"tm-a": [], "tm-b": []})
        lines = err.getvalue().splitlines()
        self.assertEqual(len(lines), 2, lines)
        self.assertIn("tm-a", lines[0] + lines[1])
        self.assertIn("dubious ownership", err.getvalue())

    def test_a_cwd_that_is_not_a_directory_runs_no_git(self):
        def run(*a, **k):
            raise AssertionError("git must not run")
        self.assertEqual(fl.collect_worktrees(["tm-a"], {"tm-a": os.path.join(self.dir, "missing")}, {}, run), {"tm-a": []})

    def test_only_the_read_only_list_command_runs(self):
        seen = []

        def run(cmd, **k):
            seen.append(cmd)
            return Res(0, "")
        fl.collect_worktrees(["tm-a"], {"tm-a": self.dir}, {}, run)
        self.assertEqual(seen, [["git", "-C", self.dir, "worktree", "list", "--porcelain"]])


class TestHarnessAndPage(unittest.TestCase):
    def snap(self, worktrees):
        with tempfile.TemporaryDirectory() as t:
            inbox, proj = os.path.join(t, "inbox"), os.path.join(t, "projects")
            os.makedirs(inbox)
            os.makedirs(proj)
            json.dump({"tm-a": {"state": "idle", "idle_min": 1}, "tm-b": {"state": "idle", "idle_min": 1}}, open(os.path.join(inbox, "dashboard-live.json"), "w"))
            kw = {} if worktrees is None else {"worktrees": worktrees}
            return {s["name"]: s for s in dh.build(inbox, proj, [], [], now=1792576800, **kw)["sessions"]}

    def test_each_session_carries_its_rows_or_an_empty_list(self):
        rows = fl.parse_worktrees(PORCELAIN)
        s = self.snap({"tm-a": rows})
        self.assertEqual(len(s["tm-a"]["worktrees"]), 5)
        self.assertEqual(s["tm-b"]["worktrees"], [])
        self.assertEqual(self.snap(None)["tm-a"]["worktrees"], [])
        json.dumps(s)   # serialisable as /api/harness serves it

    def test_the_drawer_shows_the_own_checkout_and_the_agent_worktrees(self):
        src = open(LIVE, encoding="utf-8").read()
        for needle in ("function worktreesView(h)", "wt: s.worktrees || []", "awt: s.agent_worktrees || []", "worktreesView(h) + \"</div>\"", "w.current",
                       "Agent worktrees ("):
            self.assertIn(needle, src)
        # owner ruling: no repo-wide count, no other worktrees, no flags
        for gone in ("Worktrees (", ">this session<", "prunable", 'class="wf"'):
            self.assertNotIn(gone, src)

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_drawer_renders_current_row_path_and_branch_or_detached_sha(self):
        src = open(LIVE, encoding="utf-8").read()
        a = src.index("function wtRow(")
        b = src.index("function harnessView(h)")
        rows = [
            {"path": "/w/app", "branch": "main", "short": "1111111", "detached": False, "bare": False, "current": False},
            {"path": "/w/app-x", "branch": None, "short": "2222222", "detached": True, "bare": False, "current": True},
        ]
        script = ("const esc = (v) => String(v);\n" + src[a:b] + "\nconst h = {wt: %s};\nconst rows0 = %s;\n" % (json.dumps(rows), json.dumps([dict(rows[1])])) +
                  "const ag = [{path: '/w/app/.claude/worktrees/agent-a1', branch: 'feature-1', short: '3333333', detached: false}, {path: '/w/app/.claude/worktrees/agent-b2', branch: null, short: '4444444', detached: true}];\n"
                  "console.log(JSON.stringify([worktreesView(h), worktreesView({wt: [%s]}), worktreesView({}), worktreesView({wt: rows0, awt: ag}), worktreesView({awt: ag}), worktreesView({wt: rows0, awt: []})]));" % json.dumps(rows[0]))
        r = subprocess.run(["node", "-e", script], capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        cur, none1, none2, both, only_agents, no_agents = json.loads(r.stdout)
        self.assertIn("/w/app-x", cur)
        self.assertIn("detached 2222222", cur)
        self.assertNotIn("/w/app<", cur)
        self.assertEqual((none1, none2), ("", ""))
        self.assertNotIn("Agent worktrees", cur)   # N = 0: just the own line
        self.assertNotIn("Agent worktrees", no_agents)
        self.assertIn("Agent worktrees (2)", both)
        self.assertIn("/w/app/.claude/worktrees/agent-a1", both)
        self.assertIn("feature-1", both)
        self.assertIn("detached 4444444", both)
        self.assertLess(both.index("/w/app-x"), both.index("Agent worktrees (2)"))   # own line first
        self.assertIn("Agent worktrees (2)", only_agents)


def write_agent(proj, cwd, sid, agent):
    d = os.path.join(proj, dh.encode_cwd(cwd), sid, "subagents")
    os.makedirs(d, exist_ok=True)
    open(os.path.join(d, "agent-%s.jsonl" % agent), "w").write("{}\n")


def wt_rows(*names):
    return [{"path": "/r/app" if n == "main" else "/r/app/.claude/worktrees/" + n, "branch": "b-" + n, "short": "1234567", "detached": False,
             "bare": False, "current": n == "main"} for n in names]


def leaf(rows):
    return [r["path"].rsplit("/", 1)[1] for r in rows]


class TestAgentAttribution(unittest.TestCase):
    """#12663: a worktree .../agent-<id> belongs to the tm session whose Claude session(s) hold subagents/agent-<id>.jsonl."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.proj = os.path.join(self.tmp, "projects")
        self.cwd = "/r/app"
        write_agent(self.proj, self.cwd, "sid-a1", "aaa111")     # tm-a, first Claude session
        write_agent(self.proj, self.cwd, "sid-a2", "aaa222")     # tm-a after /clear
        write_agent(self.proj, self.cwd, "sid-b1", "bbb111")     # tm-b, same repo
        self.rows = [{"tmux_session": "tm-a", "session_id": "sid-a1", "cwd": self.cwd}, {"tmux_session": "tm-a", "session_id": "sid-a2", "cwd": self.cwd},
                     {"tmux_session": "tm-b", "session_id": "sid-b1", "cwd": self.cwd}, {"tmux_session": "tm-c", "session_id": "sid-c1", "cwd": self.cwd}]

    def test_ids_come_from_every_session_id_of_the_tm_session(self):
        ids = fl.session_agent_ids(self.proj, self.rows, ["tm-a", "tm-b", "tm-c", "tm-none"])
        self.assertEqual(ids, {"tm-a": {"aaa111", "aaa222"}, "tm-b": {"bbb111"}, "tm-c": set(), "tm-none": set()})

    def test_an_event_cwd_in_an_agent_worktree_names_its_agent_and_folds_to_the_repo_dir(self):
        rows = self.rows + [{"tmux_session": "tm-c", "session_id": "sid-c1", "cwd": self.cwd + "/.claude/worktrees/agent-ccc111"}]
        write_agent(self.proj, self.cwd, "sid-c1", "ccc222")   # the transcript dir is the repo's, not the worktree's
        self.assertEqual(fl.session_agent_ids(self.proj, rows, ["tm-c"]), {"tm-c": {"ccc111", "ccc222"}})

    def test_bad_rows_and_unsafe_ids_are_ignored(self):
        bad = [None, "x", {"tmux_session": ["tm-a"], "session_id": "sid-a1", "cwd": self.cwd}, {"tmux_session": "tm-a", "session_id": "../sid-a1", "cwd": self.cwd},
               {"tmux_session": "tm-a", "session_id": "sid-a1", "cwd": 5}]
        self.assertEqual(fl.session_agent_ids(self.proj, bad, ["tm-a"]), {"tm-a": set()})
        self.assertEqual(fl.session_agent_ids(os.path.join(self.tmp, "none"), self.rows, ["tm-a"]), {"tm-a": set()})

    def test_only_a_sessions_own_agent_worktrees_are_attributed(self):
        rows = wt_rows("main", "agent-aaa111", "agent-aaa222", "agent-bbb111", "agent-zzz999", "feature-x", "agent-aaa111-old")
        ids = fl.session_agent_ids(self.proj, self.rows, ["tm-a", "tm-b", "tm-c"])
        got = {n: leaf(fl.agent_worktrees(rows, ids[n])) for n in ids}
        self.assertEqual(got, {"tm-a": ["agent-aaa111", "agent-aaa222"], "tm-b": ["agent-bbb111"], "tm-c": []})   # zzz999, feature-x, -old: nobody's
        self.assertEqual(fl.agent_worktrees(rows, {"main"}), [])   # a non-agent dir name never matches

    def test_the_current_and_bare_rows_are_not_agent_rows(self):
        rows = wt_rows("agent-aaa111")
        rows[0]["current"] = True
        self.assertEqual(fl.agent_worktrees(rows, {"aaa111"}), [])
        self.assertEqual(fl.agent_worktrees([dict(rows[0], current=False, bare=True)], {"aaa111"}), [])

    def test_build_serves_agent_worktrees_and_keeps_worktrees(self):
        inbox = os.path.join(self.tmp, "inbox")
        os.makedirs(inbox)
        json.dump({n: {"state": "idle", "idle_min": 1} for n in ("tm-a", "tm-b", "tm-c")}, open(os.path.join(inbox, "dashboard-live.json"), "w"))
        with open(os.path.join(inbox, "events.jsonl"), "w") as f:
            for r in self.rows:
                f.write(json.dumps(r) + "\n")
        rows = wt_rows("main", "agent-aaa111", "agent-bbb111", "agent-zzz999")
        snap = {s["name"]: s for s in dh.build(inbox, self.proj, [], [], now=1792576800, worktrees={n: rows for n in ("tm-a", "tm-b", "tm-c")})["sessions"]}
        self.assertEqual(leaf(snap["tm-a"]["agent_worktrees"]), ["agent-aaa111"])
        self.assertEqual(leaf(snap["tm-b"]["agent_worktrees"]), ["agent-bbb111"])
        self.assertEqual(snap["tm-c"]["agent_worktrees"], [])
        self.assertEqual(len(snap["tm-a"]["worktrees"]), 4)   # backwards compatible: the full list is still served
        json.dumps(snap)


class TestHarnessCollectsOnlyShownSessions(unittest.TestCase):
    """#12663: GET /api/harness runs git only for the sessions the snapshot shows, so a hidden tm-* pane (the Architect's poller) spends none of the budget."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        t = os.path.realpath(self._tmp.name)
        inbox, proj = os.path.join(t, "inbox"), os.path.join(t, "projects")
        os.makedirs(inbox)
        os.makedirs(proj)
        json.dump({"tm-a": {"state": "idle", "idle_min": 1}}, open(os.path.join(inbox, "dashboard-live.json"), "w"))
        self.dirs = {n: os.path.join(t, n) for n in ("tm-a", fl.POLLER)}
        for d in self.dirs.values():
            os.makedirs(d)
        page = os.path.join(t, "index.html")
        open(page, "w").write("<html><head></head><body></body></html>")
        self.srv = serve.DashboardServer(0, ds.Store(os.path.join(t, "q")), page, projects={}, inbox=inbox, claude_projects=proj)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.addCleanup(self.srv.server_close)
        self.addCleanup(self.srv.shutdown)
        self.asked = []

    def harness(self, budget_s):
        real = fl.collect_worktrees

        def run(cmd, **k):
            self.asked.append(cmd[2])
            return Res(0, PORCELAIN)
        with mock.patch.object(dh, "pane_cwds", lambda *a, **k: dict(self.dirs)), mock.patch.object(dh, "tmux_sessions", lambda *a, **k: set(self.dirs)), \
                mock.patch.object(dh, "collect_worktrees", lambda names, pane, rec: real(names, pane, rec, run, budget_s=budget_s)):
            with urllib.request.urlopen(f"http://127.0.0.1:{self.srv.server_address[1]}/api/harness", timeout=5) as r:
                return json.loads(r.read())

    def test_a_hidden_session_runs_no_git(self):
        snap = self.harness(5)
        self.assertEqual([s["name"] for s in snap["sessions"]], ["tm-a"])
        self.assertEqual(self.asked, [self.dirs["tm-a"]])   # nothing is asked for the poller
        self.assertEqual(len(snap["sessions"][0]["worktrees"]), 5)
        self.assertFalse(snap["worktrees_partial"])

    def test_a_spent_budget_is_flagged_in_the_snapshot(self):
        snap = self.harness(0)
        self.assertEqual(snap["sessions"][0]["worktrees"], [])
        self.assertTrue(snap["worktrees_partial"])


class TestShownNamesFallback(unittest.TestCase):
    """#13273: with dashboard-live.json and dashboard-feed.json both absent, GET /api/harness and build() still list the fleet and its worktrees."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        t = os.path.realpath(self._tmp.name)
        self.inbox, self.proj = os.path.join(t, "inbox"), os.path.join(t, "projects")
        os.makedirs(self.inbox)
        os.makedirs(self.proj)
        self.dirs = {n: os.path.join(t, n) for n in ("tm-a", "tm-b", ARCH, fl.POLLER)}
        for d in self.dirs.values():
            os.makedirs(d)
        page = os.path.join(t, "index.html")
        open(page, "w").write("<html><head></head><body></body></html>")
        self.srv = serve.DashboardServer(0, ds.Store(os.path.join(t, "q")), page, projects={}, inbox=self.inbox, claude_projects=self.proj)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.addCleanup(self.srv.server_close)
        self.addCleanup(self.srv.shutdown)

    def test_http_snapshot_lists_tmux_sessions_and_their_worktrees_without_live_or_feed(self):
        real, asked = fl.collect_worktrees, []

        def run(cmd, **k):
            asked.append(cmd[2])
            return Res(0, PORCELAIN)
        with mock.patch.object(dh, "pane_cwds", lambda *a, **k: dict(self.dirs)), mock.patch.object(dh, "tmux_sessions", lambda *a, **k: set(self.dirs)), \
                mock.patch.object(dh, "collect_worktrees", lambda names, pane, rec: real(names, pane, rec, run, budget_s=5)):
            with urllib.request.urlopen(f"http://127.0.0.1:{self.srv.server_address[1]}/api/harness", timeout=5) as r:
                snap = json.loads(r.read())
        self.assertEqual([s["name"] for s in snap["sessions"]], ["tm-a", "tm-b"])   # the Architect and its poller are not fleet sessions
        self.assertEqual(sorted(asked), sorted([self.dirs["tm-a"], self.dirs["tm-b"]]))
        for s in snap["sessions"]:
            self.assertEqual(len(s["worktrees"]), 5)
            self.assertEqual(s["status"], "waiting")
        self.assertEqual(snap["sources"]["fleet"], "ok")
        self.assertEqual(snap["sources"]["live"], "missing")

    def test_build_uses_poll_state_when_tmux_cannot_be_asked(self):
        json.dump({"sessions": {"tm-a": "%1", ARCH: "%0"}}, open(os.path.join(self.inbox, "poll-state.json"), "w"))
        snap = dh.build(self.inbox, self.proj, [], [], now=1792576800, tmux=None, worktrees={"tm-a": fl.parse_worktrees(PORCELAIN)})
        self.assertEqual([s["name"] for s in snap["sessions"]], ["tm-a"])
        self.assertEqual(len(snap["sessions"][0]["worktrees"]), 5)
        self.assertEqual(snap["sources"]["fleet"], "missing")   # the names are shown, but no tmux server was read

    def test_an_unreadable_fallback_is_reported_not_shown_as_a_healthy_empty_fleet(self):
        snap = dh.build(self.inbox, self.proj, [], [], now=1792576800, tmux=None)
        self.assertEqual(snap["sessions"], [])
        self.assertEqual(snap["sources"]["fleet"], "missing")

    def write(self, name, body):
        with open(os.path.join(self.inbox, name), "w") as f:
            json.dump(body, f)

    def rows(self, tmux, sdocs=()):
        """({name: (raw_state, status)}, sources.fleet) of build() with these live tmux sessions."""
        snap = dh.build(self.inbox, self.proj, list(sdocs), [], now=1792576800, tmux=tmux)
        return {s["name"]: (s["raw_state"], s["status"]) for s in snap["sessions"]}, snap["sources"].get("fleet")

    def test_a_partial_file_hides_no_live_session_and_keeps_its_own_values(self):   # #14005
        for name, body in (("dashboard-live.json", {"tm-a": {"state": "working", "idle_min": 0}}),
                           ("dashboard-feed.json", {"sessions": {"tm-a": {"live_state": "working"}}})):
            with self.subTest(file=name):
                self.write(name, body)
                self.assertEqual(self.rows({"tm-a", "tm-b", ARCH, fl.POLLER}), ({"tm-a": ("working", "working"), "tm-b": (None, "waiting")}, "ok"))
                os.remove(os.path.join(self.inbox, name))

    def test_an_old_file_hides_no_live_session_and_brings_no_ended_one_back(self):   # #14005
        docs = [{"name": "tm-ended", "updated": "2026-10-21T09:00:00Z"}]   # ended an hour ago; the file does not name it
        for name, body in (("dashboard-live.json", {"tm-old": {"state": "working", "idle_min": 0}}),
                           ("dashboard-feed.json", {"sessions": {"tm-old": {"live_state": "working"}}})):
            with self.subTest(file=name):
                self.write(name, body)
                self.assertEqual(self.rows({"tm-a"}, docs), ({"tm-a": (None, "waiting")}, "ok"))
                self.assertEqual(self.rows(set(), docs), ({}, "ok"))   # tmux was read and runs nothing
                os.remove(os.path.join(self.inbox, name))

    def test_a_named_session_that_just_ended_stays_inactive_while_its_doc_is_recent(self):   # #14005
        self.write("dashboard-live.json", {"tm-a": {"state": "idle"}, "tm-b": {"state": "idle"}})
        docs = [{"name": "tm-b", "updated": "2026-10-21T09:00:00Z"}]
        self.assertEqual({n: v[1] for n, v in self.rows({"tm-a"}, docs)[0].items()}, {"tm-a": "waiting", "tm-b": "inactive"})

    def test_a_file_s_names_stay_when_a_server_or_tmux_itself_cannot_be_read(self):   # #14005
        self.write("dashboard-live.json", {"tm-a": {"state": "idle"}})
        some = dh_base.TmuxSessions({"tm-b"})
        some.partial = True
        self.assertEqual(self.rows(some), ({"tm-a": ("idle", "waiting"), "tm-b": (None, "waiting")}, "missing"))
        self.assertEqual(self.rows(None), ({"tm-a": ("idle", "waiting")}, "missing"))

    def test_a_file_s_names_stand_beside_a_plain_list_and_the_live_sessions_are_added(self):
        self.assertEqual(dh.shown_names({"tm-x": {}}, None, ["tm-a"]), ["tm-x"])
        self.assertEqual(dh.shown_names(None, {"sessions": {"tm-y": {}}}, ["tm-a"]), ["tm-y"])
        self.assertEqual(dh.shown_names({}, {"sessions": {}}, ["tm-a"]), ["tm-a"])
        json.dump({"tm-x": {"state": "idle", "idle_min": 1}}, open(os.path.join(self.inbox, "dashboard-live.json"), "w"))
        snap = dh.build(self.inbox, self.proj, [], [], now=1792576800, tmux={"tm-a", "tm-x"})
        self.assertEqual([s["name"] for s in snap["sessions"]], ["tm-a", "tm-x"])   # #14005: was ["tm-x"], with tm-a hidden
        self.assertEqual(snap["sources"]["fleet"], "ok")


FAKE_TMUX = """#!/bin/sh
server=default
[ "$1" = -u ] && shift
case "$1" in -L|-S) server=$(basename "$2"); shift 2 ;; esac
echo "$server $1" >> "$FAKE_TMUX/asked"
[ -e "$FAKE_TMUX/$server.stuck" ] && exec sleep 30
[ -e "$FAKE_TMUX/$server.error" ] && { cat "$FAKE_TMUX/$server.error" >&2; exit 1; }
[ -e "$FAKE_TMUX/$server.$1" ] || { echo "no server running on /x/$server" >&2; exit 1; }
cat "$FAKE_TMUX/$server.$1"
"""
WS, WS2 = "tm-ws-api-0123456789ab", "tm-ws-web-ba9876543210"


class TestEveryTmuxServer(unittest.TestCase):
    """#13273: GET /api/harness lists a PM on a `tm-ws-*` server like one on the default server. `tmux` on PATH is a script that answers from
    files; the workspace servers are plain listening sockets in a scratch directory, so no real tmux server is contacted."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir="/tmp")   # a unix socket path holds 104 bytes on macOS
        self.addCleanup(tmp.cleanup)
        self.t = os.path.realpath(tmp.name)
        self.inbox, self.fake, self.socks = (os.path.join(self.t, d) for d in ("inbox", "fake", f"tmux-{os.getuid()}"))
        for d in (self.inbox, self.fake, self.socks, os.path.join(self.t, "projects"), os.path.join(self.t, "bin")):
            os.makedirs(d)
        exe = os.path.join(self.t, "bin", "tmux")
        with open(exe, "w") as f:
            f.write(FAKE_TMUX)
        os.chmod(exe, 0o755)
        env = mock.patch.dict(os.environ, {"PATH": os.path.join(self.t, "bin") + os.pathsep + os.environ["PATH"], "FAKE_TMUX": self.fake, "TMUX_TMPDIR": self.t})
        env.start()
        self.addCleanup(env.stop)

    def put(self, name, text=""):
        with open(os.path.join(self.fake, name), "w") as f:
            f.write(text)

    def listen(self, server):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(s.close)
        s.bind(os.path.join(self.socks, server))
        s.listen(16)
        return s

    def server(self, server, *sessions):
        if server != "default":
            self.listen(server)
        for n in sessions:
            os.makedirs(os.path.join(self.t, n), exist_ok=True)
        self.put(f"{server}.list-sessions", "".join(n + "\n" for n in sessions))
        self.put(f"{server}.list-panes", "".join(f"{n}\t11\t{os.path.join(self.t, n)}\n" for n in sessions))

    def asked(self):
        with open(os.path.join(self.fake, "asked")) as f:
            return {line.split()[0] for line in f}

    def harness(self):
        page = os.path.join(self.t, "index.html")
        with open(page, "w") as f:
            f.write("<html><head></head><body></body></html>")
        srv = serve.DashboardServer(0, ds.Store(os.path.join(self.t, "q")), page, projects={}, inbox=self.inbox, claude_projects=os.path.join(self.t, "projects"))
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        real = fl.collect_worktrees
        with mock.patch.object(dh, "collect_worktrees", lambda names, pane, rec: real(names, pane, rec, lambda *a, **k: Res(0, PORCELAIN))):
            with urllib.request.urlopen(f"http://127.0.0.1:{srv.server_address[1]}/api/harness", timeout=20) as r:
                snap = json.loads(r.read())
        return {s["name"]: (s["status"], len(s["worktrees"])) for s in snap["sessions"]}, snap["sources"]["fleet"]

    def test_a_pm_only_on_a_workspace_server_is_listed_active_with_its_worktrees(self):
        self.server("default", ARCH)
        self.server(WS, "tm-pm")
        self.assertEqual(self.harness(), ({"tm-pm": ("waiting", 5)}, "ok"))

    def test_sessions_of_both_kinds_of_server_are_merged(self):
        self.server("default", "tm-a", "tm-both")
        self.server(WS, "tm-pm", "tm-both")
        self.server(WS2, "tm-web")
        self.assertEqual(self.harness(), ({n: ("waiting", 5) for n in ("tm-a", "tm-both", "tm-pm", "tm-web")}, "ok"))

    def test_a_file_that_misses_a_session_on_a_second_server_hides_it_from_neither_the_list_nor_git(self):   # #14005
        self.server("default", "tm-a")
        self.server(WS, "tm-pm")
        with open(os.path.join(self.inbox, "dashboard-live.json"), "w") as f:
            json.dump({"tm-a": {"state": "idle"}, "tm-old": {"state": "working"}}, f)
        self.assertEqual(self.harness(), ({n: ("waiting", 5) for n in ("tm-a", "tm-pm")}, "ok"))

    def test_a_server_that_is_gone_or_has_no_sessions_is_not_a_failure(self):
        for err in ("no server running on /x/default", "error connecting to /x/default (No such file or directory)"):
            self.put("default.error", err + "\n")
            if not os.path.exists(os.path.join(self.socks, WS)):
                self.server(WS)                 # alive, no sessions
                self.server(WS2, "tm-web")
                self.listen("tm-ws-old-000000000000").close()   # the socket file stays, nothing answers
            self.assertEqual(self.harness(), ({"tm-web": ("waiting", 5)}, "ok"), err)
        self.assertEqual(self.asked(), {"default", WS, WS2})

    def test_one_unreadable_server_is_reported_and_hides_no_other(self):
        self.server("default", "tm-a")
        self.server(WS, "tm-pm")
        self.server(WS2, "tm-web")
        self.put(f"{WS2}.error", "server exited unexpectedly\n")
        with open(os.path.join(self.inbox, "poll-state.json"), "w") as f:
            json.dump({"sessions": {"tm-web": "%1", "tm-a": "%0"}}, f)
        rows, fleet = self.harness()
        self.assertEqual(fleet, "missing")
        self.assertEqual({n: rows[n] for n in ("tm-a", "tm-pm")}, {n: ("waiting", 5) for n in ("tm-a", "tm-pm")})
        self.assertIn("tm-web", rows)   # the poller saw it: still listed

    def test_an_unreadable_default_server_is_reported_beside_a_readable_workspace_one(self):
        self.server("default", "tm-a")
        self.put("default.error", "protocol version mismatch\n")
        self.server(WS, "tm-pm")
        self.assertEqual(self.harness(), ({"tm-pm": ("waiting", 5)}, "missing"))

    def test_a_workspace_socket_that_refuses_us_or_a_hidden_directory_is_unread_not_gone(self):
        self.server("default", "tm-a")
        found, fleet_poll_io = [], dh_base.fleet_poll_io

        class Denied(socket.socket):
            def connect(self, path):
                raise PermissionError(13, "Permission denied")
        self.listen(WS)
        with mock.patch.object(fleet_poll_io.socket, "socket", Denied):
            self.assertEqual(fleet_poll_io.workspace_servers(self.socks, found), [])
            self.assertTrue(fl.tmux_sessions().partial)
        self.assertEqual(found, [WS])
        with mock.patch.object(fleet_poll_io.os, "listdir", side_effect=PermissionError(13, "Permission denied")):
            names = fl.tmux_sessions()
        self.assertEqual((names, names.partial), ({"tm-a"}, True))

    def test_several_stuck_servers_share_one_time_limit(self):
        self.server("default", "tm-a")
        for s in (WS, WS2, "tm-ws-c-000000000000"):
            self.server(s, "tm-stuck")
            self.put(f"{s}.stuck")
        t = time.monotonic()
        names = fl.tmux_sessions()
        took = time.monotonic() - t
        self.assertEqual((names, names.partial), ({"tm-a"}, True))
        self.assertLess(took, 2 * dh_base.TMUX_TIMEOUT_S)   # one after another, they would take three limits

    def test_tmux_socket_pins_one_server(self):
        self.server("default", "tm-a")
        self.server(WS, "tm-pm")
        self.put("own.sock.list-sessions", "tm-own\n")
        with mock.patch.dict(os.environ, {"TMUX_SOCKET": "/x/own.sock"}):
            names = fl.tmux_sessions()
        self.assertEqual((names, names.partial, self.asked()), ({"tm-own"}, False, {"own.sock"}))

    def panes(self, server, *rows):
        """`server` lists one Projects-view pane per (session, project directory)."""
        self.put(f"{server}.list-panes", "".join(f"{n}\t@1\t%1\t{os.path.join(self.t, d)}\tclaude\t0\t1792576800\n" for n, d in rows))

    def projects(self):
        """({project: session names}, sources.fleet) of the Projects view over two registered checkouts, with its default panes source."""
        for d in ("web", "api"):
            os.makedirs(os.path.join(self.t, d), exist_ok=True)
        view = dp.ProjectsView(lambda: [{"name": d, "path": os.path.join(self.t, d)} for d in ("web", "api")], dict, lifecycle=dict, arch_dir=self.t)
        out = view.get({})
        return {p["id"]: [s["name"] for s in p["sessions"]] for p in out["projects"]}, out.get("sources", {}).get("fleet")

    def test_projects_view_lists_the_sessions_of_every_server(self):   # #13310, #14005
        self.panes("default", ("tm-web", "web"), ("tm-both", "web"))
        self.listen(WS)
        self.panes(WS, ("tm-api", "api"), ("tm-both", "api"))
        self.assertEqual(self.projects(), ({"web": ["tm-both", "tm-web"], "api": ["tm-api", "tm-both"]}, "ok"))
        self.assertEqual(self.asked(), {"default", WS})

    def test_projects_view_with_the_default_server_alone(self):
        self.panes("default", ("tm-web", "web"))
        self.assertEqual(self.projects(), ({"web": ["tm-web"], "api": []}, "ok"))
        self.assertEqual(self.asked(), {"default"})

    def test_projects_view_reports_an_unreadable_server_and_hides_no_other(self):
        for bad, seen in ((WS, {"web": ["tm-web"], "api": []}), ("default", {"web": [], "api": ["tm-api"]})):
            with self.subTest(unreadable=bad):
                self.panes("default", ("tm-web", "web"))
                if not os.path.exists(os.path.join(self.socks, WS)):
                    self.listen(WS)
                self.panes(WS, ("tm-api", "api"))
                self.put(f"{bad}.error", "server exited unexpectedly\n")
                self.assertEqual(self.projects(), (seen, "missing"))
                os.remove(os.path.join(self.fake, f"{bad}.error"))

    def test_projects_view_without_tmux_is_unread_and_without_a_server_is_empty(self):
        self.assertEqual(self.projects(), ({"web": [], "api": []}, "ok"))   # tmux answers "no server running"
        with mock.patch.dict(os.environ, {"PATH": self.fake}):   # no tmux on PATH
            self.assertEqual(self.projects(), ({"web": [], "api": []}, "missing"))

    def test_projects_view_asks_only_a_pinned_server(self):
        self.panes("default", ("tm-web", "web"))
        self.panes("own.sock", ("tm-own", "api"))
        with mock.patch.dict(os.environ, {"TMUX_SOCKET": "/x/own.sock"}):
            self.assertEqual(self.projects(), ({"web": [], "api": ["tm-own"]}, "ok"))
        self.assertEqual(self.asked(), {"own.sock"})

    def test_a_partial_answer_keeps_the_live_file_s_word_for_the_unread_server(self):
        tmux = dh_base.TmuxSessions({"tm-pm"})
        live = {"tm-a": {"state": "idle"}}
        self.assertEqual(set(fl.fleet_status([], None, tmux, live)["sessions"]), {"tm-pm"})   # a complete answer wins over the live file
        tmux.partial = True
        self.assertEqual({n: v["status"] for n, v in fl.fleet_status([], None, tmux, live)["sessions"].items()}, {"tm-a": "waiting", "tm-pm": "waiting"})


@unittest.skipUnless(shutil.which("git"), "git not installed")
class TestRealGit(unittest.TestCase):
    def git(self, cwd, *args):
        env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull, GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.com",
                   GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.com")
        subprocess.run(["git", "-C", cwd, *args], check=True, capture_output=True, env=env)

    def test_main_linked_and_non_git(self):
        with tempfile.TemporaryDirectory() as t:
            t = os.path.realpath(t)
            repo, linked, plain = os.path.join(t, "app"), os.path.join(t, "app-feature-x"), os.path.join(t, "plain")
            os.makedirs(repo)
            os.makedirs(plain)
            self.git(repo, "init", "-q", "-b", "main")
            self.git(repo, "commit", "-q", "--allow-empty", "-m", "init")
            self.git(repo, "worktree", "add", "-q", "-b", "feature-x", linked)
            before = sorted(os.listdir(t))
            out = fl.collect_worktrees(["tm-a", "tm-b", "tm-c"], {"tm-a": repo, "tm-b": linked, "tm-c": plain}, {})
            self.assertEqual([(r["path"], r["branch"]) for r in out["tm-a"]], [(repo, "main"), (linked, "feature-x")])
            self.assertEqual([r["current"] for r in out["tm-a"]], [True, False])
            self.assertEqual([r["current"] for r in out["tm-b"]], [False, True])
            self.assertEqual(out["tm-c"], [])
            self.assertEqual(sorted(os.listdir(t)), before)   # nothing created or removed


NODE_HARNESS = """
const wtMap = %s;
const txt = (v) => (v == null ? "" : String(v));
const bound = [];
const bindOpen = (d, key, def) => bound.push([key, def]);
function el(tag, cls, text) { const n = {tag, cls: cls || "", text: text == null ? "" : String(text), kids: []}; n.append = (...k) => n.kids.push(...k); n.appendChild = (k) => n.kids.push(k); return n; }
const flat = (n) => [n.text].concat(n.kids.map(flat)).join("|");
%s
const out = {};
%s
console.log(JSON.stringify(out));
"""


class TestRootPage(unittest.TestCase):
    """#12663: the root page (index.html) shows each session row only its own worktree, from GET /api/harness."""

    @classmethod
    def setUpClass(cls):
        cls.src = open(INDEX, encoding="utf-8").read()

    def test_wiring_keeps_only_the_current_row_per_poll(self):
        self.assertIn('fetch("/api/harness"', self.src)
        self.assertIn("w.current", self.src)
        self.assertIn("worktreeEl(s)", self.src)
        self.assertIn("agentWorktreesEl(s)", self.src)
        self.assertIn("x.agent_worktrees", self.src)
        self.assertEqual(self.src.count("function worktreeEl"), 1)
        self.assertEqual(self.src.count("setInterval(pollWt, 15000)"), 1)
        # owner ruling: no repo-wide count chip and no list of the other worktrees
        self.assertNotIn("worktreesEl", self.src)
        self.assertNotIn('"wt "', self.src)
        self.assertNotIn("Worktrees (", self.src)

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_row_shows_path_and_branch_or_detached_sha_and_nothing_else(self):
        a = self.src.index("const wtRef = ")
        b = self.src.index("function renderSession(")
        fn = self.src[a:b]
        wt = {
            "tm-a": {"cur": {"path": "/w/app", "branch": "main", "short": "1111111", "detached": False, "bare": False, "current": True}, "agents": []},
            "tm-d": {"cur": {"path": "/w/app-x", "branch": None, "short": "2222222", "detached": True, "bare": False, "current": True}, "agents": [
                {"path": "/w/app/.claude/worktrees/agent-a1", "branch": "feature-1", "short": "3333333", "detached": False},
                {"path": "/w/app/.claude/worktrees/agent-b2", "branch": None, "short": "4444444", "detached": True}]},
            "tm-g": {"cur": None, "agents": [{"path": "/w/app/.claude/worktrees/agent-c3", "branch": "x", "short": "5555555", "detached": False}]},
        }
        script = NODE_HARNESS % (json.dumps(wt), fn,
                                 'out.a = flat(worktreeEl({name: "tm-a", id: "a"})); out.d = flat(worktreeEl({name: "tm-d", id: "d"})); '
                                 'out.none = worktreeEl({name: "tm-none", id: "n"}); out.noneAg = agentWorktreesEl({name: "tm-a"}); '
                                 'bound.length = 0; out.ag = flat(agentWorktreesEl({name: "tm-d", id: "d"})); out.bound = bound.slice(); out.g = flat(worktreeEl({name: "tm-g"}));')
        r = subprocess.run(["node", "-e", script], capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        got = json.loads(r.stdout)
        self.assertIn("/w/app", got["a"])
        self.assertIn("main", got["a"])
        self.assertIn("/w/app-x", got["d"])
        self.assertIn("detached 2222222", got["d"])
        self.assertNotIn("this session", got["a"])
        self.assertIsNone(got["none"])   # no current row (no git repo): nothing shown
        self.assertNotIn("agent worktree", got["a"])   # N = 0: just the own line, no list element
        self.assertIsNone(got["noneAg"])
        self.assertIn("2 agent worktrees", got["d"])
        self.assertIn("Agent worktrees (2)", got["ag"])
        self.assertIn("/w/app/.claude/worktrees/agent-a1  \u00b7  feature-1", got["ag"])
        self.assertIn("detached 4444444", got["ag"])
        self.assertEqual(got["bound"], [["swt:d", False]])   # the list is persisted like every other details element, so an opened one survives a render
        self.assertEqual(got["g"].strip("|"), "1 agent worktree")


def _no_subprocess(*a, **k):
    raise AssertionError("a size read ran a subprocess: %r" % (a,))


def survey_reply(projects, **over):
    """One mpm.mcp.dispatch reply as tm's socket sends it: the MCP response inside the JSON-RPC result."""
    body = dict({"freshness": "cached", "partial": False, "root": {"projects": projects}}, **over)
    return json.dumps({"jsonrpc": "2.0", "id": 1, "result": {"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": json.dumps(body)}], "isError": False}}})


class TestSizes(unittest.TestCase):
    """The Worktrees view's size bars come from the tm daemon's cached disk survey, never from a walk or a subprocess."""
    A, B, C = "/w/app", "/w/app/.claude/worktrees/agent-a1", "/w/app/.claude/worktrees/agent-b2"

    def setUp(self):
        fl._sizes.update(at=None, map={})
        fl._WT_LOGGED.clear()
        self.addCleanup(fl._sizes.update, at=None, map={})

    def snap(self, sizes):
        rows = [dict(r, current=r["path"] == self.A) for r in fl.parse_worktrees(
            "worktree %s\nHEAD %s\nbranch refs/heads/main\n\nworktree %s\nHEAD %s\nbranch refs/heads/a1\n\nworktree %s\nHEAD %s\nbranch refs/heads/b2\n"
            % (self.A, "1" * 40, self.B, "2" * 40, self.C, "3" * 40))]
        with tempfile.TemporaryDirectory() as t:
            inbox, proj = os.path.join(t, "inbox"), os.path.join(t, "projects")
            os.makedirs(inbox)
            os.makedirs(proj)
            json.dump({"tm-a": {"state": "idle", "idle_min": 1}}, open(os.path.join(inbox, "dashboard-live.json"), "w"))
            return dh.build(inbox, proj, [], [], now=1792576800, worktrees={"tm-a": rows}, sizes=sizes)

    def page(self, snap):
        """[[dir, class, --pct, title]] of the Worktrees view's rows for `snap`, built by the page code under node."""
        from test_dashboard_worktree_view import BLOCK, DOM, STATE
        prelude = DOM + 'Object.defineProperty(N.prototype, "style", {get() { const n = this; return n._st || (n._st = {setProperty(k, v) { n.attrs[k] = v; }}); }});\n'
        body = ("const es = worktreeEntries(%s); const ctx = {session: () => null, items: () => [], goals: () => [], scale: wtScale(es)};\n"
                "const out = es.map((e) => { const d = worktreeRowEl(e, ctx), s = d.children[0]; return [e.dir, d.className, d.attrs['--pct'] || null, s.title || null]; });\n"
                "console.log(JSON.stringify(out));" % json.dumps(snap))
        r = subprocess.run(["node", "-e", prelude + STATE + "\n" + BLOCK + "\n" + body], capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout)

    def test_survey_sizes_reads_the_reply_and_refuses_other_shapes(self):
        reply = survey_reply([{"worktrees": [{"path": self.A, "bytes": 4096}, {"path": self.B, "bytes": None}, {"path": self.C, "bytes": True}]}])
        self.assertEqual(fl.survey_sizes(reply), {self.A: 4096})   # unmeasured and non-integer counts are left out, never guessed
        for bad in ("", "not json", json.dumps({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "x"}}),
                    json.dumps({"result": {"result": {"isError": True, "content": [{"text": "boom"}]}}})):
            with self.assertRaises(Exception, msg=bad):
                fl.survey_sizes(bad)

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_stubbed_sizes_reach_the_rows_scaled_to_the_largest(self):
        stub = survey_reply([{"worktrees": [{"path": self.A, "bytes": 4 << 30}, {"path": self.B, "bytes": 1 << 30}, {"path": "/elsewhere", "bytes": 9 << 30}]}])
        clock = iter([0.0, 10.0, 400.0]).__next__
        calls = []
        fetch = lambda: calls.append(1) or fl.survey_sizes(stub)   # noqa: E731
        with mock.patch.object(subprocess, "run", _no_subprocess), mock.patch.object(subprocess, "Popen", _no_subprocess):
            sizes = fl.worktree_sizes(fetch=fetch, clock=clock)
            self.assertIs(fl.worktree_sizes(fetch=fetch, clock=clock), sizes)   # 10 s later: the cached map, no read
            fl.worktree_sizes(fetch=fetch, clock=clock)   # past the 300 s TTL: read again, lazily, on the request
            snap = self.snap(sizes)
        self.assertEqual(len(calls), 2)
        s = snap["sessions"][0]
        self.assertEqual({w["path"]: w.get("bytes") for w in s["worktrees"]}, {self.A: 4 << 30, self.B: 1 << 30, self.C: None})
        self.assertEqual([w.get("bytes") for w in s["agent_worktrees"]], [])   # no subagent of tm-a: the agent rows are not attributed here
        snap["sessions"][0]["agent_worktrees"] = [dict(w, era="current") for w in s["worktrees"] if w["path"] != self.A]
        rows = {r[0]: r for r in self.page(snap)}
        self.assertIn("has-pct", rows["app"][1])
        self.assertEqual((rows["app"][2], rows["agent-a1"][2]), ("100%", "25%"))   # relative to the largest shown, not to the disk
        self.assertEqual(rows["app"][3], "4.0 GB · 80.0% of the 5.0 GB shown")
        self.assertEqual(rows["agent-a1"][3], "1.0 GB · 20.0% of the 5.0 GB shown")
        self.assertNotIn("has-pct", rows["agent-b2"][1])   # not measured: no bar and no number, never a guess
        self.assertIsNone(rows["agent-b2"][3])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_an_empty_or_failed_size_map_gives_rows_without_bars_and_no_subprocess(self):
        def boom():
            raise ConnectionRefusedError("tm is down")
        with tempfile.TemporaryDirectory() as t, mock.patch.dict(os.environ, {"TM_HEALTH_SOCKET": os.path.join(t, "absent.sock")}), \
                mock.patch.object(subprocess, "run", _no_subprocess), mock.patch.object(subprocess, "Popen", _no_subprocess), \
                redirect_stderr(io.StringIO()) as err:
            failed = fl.worktree_sizes(fetch=boom, clock=lambda: 0.0)
            fl._sizes.update(at=None)
            fl.worktree_sizes(fetch=boom, clock=lambda: 0.0)
            fl._sizes.update(at=None)
            real = fl.worktree_sizes(clock=lambda: 0.0)   # the real socket read against a socket that is not there
            snaps = [self.snap(m) for m in (failed, real, {}, None)]
        self.assertEqual((failed, real), ({}, {}))
        self.assertEqual(err.getvalue().count("disk survey unavailable (ConnectionRefusedError)"), 1)   # one line, however often it fails
        self.assertIn("disk survey unavailable (FileNotFoundError)", err.getvalue())
        for snap in snaps:
            self.assertTrue(all("bytes" not in w for w in snap["sessions"][0]["worktrees"]))
            self.assertTrue(all("has-pct" not in r[1] and r[2] is None and r[3] is None for r in self.page(snap)))

    def test_a_complete_live_survey_gives_bars(self):
        reply = survey_reply([{"worktrees": [{"path": self.A, "bytes": 4096}]}], freshness="live")   # a fast fleet: never over budget, never cached
        got = fl.worktree_sizes(fetch=lambda: fl.survey_sizes(reply), clock=lambda: 0.0)
        self.assertEqual(got, {self.A: 4096})
        snap = self.snap(got)
        self.assertEqual(snap["sessions"][0]["worktrees"][0].get("bytes"), 4096)
        if shutil.which("node"):
            self.assertIn("has-pct", {r[0]: r for r in self.page(snap)}["app"][1])

    def test_a_partial_survey_gives_no_bars(self):
        rows = [{"worktrees": [{"path": self.A, "bytes": 4096}]}]
        for over in ({"freshness": "partial"}, {"partial": True}, {"freshness": "live", "partial": True}, {"freshness": None}, {"partial": None}):
            reply = survey_reply(rows, **over)
            fl._sizes.update(at=None, map={})
            with redirect_stderr(io.StringIO()):
                got = fl.worktree_sizes(fetch=lambda: fl.survey_sizes(reply), clock=lambda: 0.0)
            self.assertEqual(got, {}, over)   # only a complete cached pass is read: never a live walk's or a cut-short map
            self.assertEqual(self.snap(got)["sessions"][0]["worktrees"][0].get("bytes"), None, over)

    def test_a_hung_or_trickling_daemon_is_cut_off_at_one_deadline(self):
        stop = threading.Event()

        def peer(srv, trickle):
            c, _ = srv.accept()
            with c:
                for _ in range(30):   # gives up after 3 s, so the pre-fix per-recv timeout ends too, late
                    if stop.wait(0.1):
                        break
                    if trickle:   # a byte every 0.1 s and no newline: each recv succeeds, so only a total deadline ends it
                        c.sendall(b"x")
        import socket
        with tempfile.TemporaryDirectory() as t:
            for trickle in (False, True):
                stop.clear()
                path = os.path.join(t, "tm-%d.sock" % trickle)
                srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                srv.bind(path)
                srv.listen(1)
                th = threading.Thread(target=peer, args=(srv, trickle), daemon=True)
                th.start()
                fl._sizes.update(at=None, map={})
                fl._WT_LOGGED.clear()
                t0 = time.monotonic()
                with redirect_stderr(io.StringIO()) as err:
                    got = fl.worktree_sizes(fetch=lambda: fl.survey_sizes(fl._survey_reply(path=path, timeout=0.5)), clock=lambda: 0.0)
                took = time.monotonic() - t0
                stop.set()
                th.join(2)
                srv.close()
                self.assertEqual(got, {}, trickle)
                self.assertLess(took, 1.0, "trickle=%s took %.2fs against a 0.5 s deadline" % (trickle, took))
                self.assertIn("TimeoutError", err.getvalue())
        self.assertLessEqual(fl.SIZE_TIMEOUT_S, 2.0)


if __name__ == "__main__":
    unittest.main()
