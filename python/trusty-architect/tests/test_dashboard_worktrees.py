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
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.request
from contextlib import redirect_stderr
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(ROOT, "scripts"))
import dashboard_fleet as fl  # noqa: E402
import dashboard_harness as dh  # noqa: E402
import dashboard_store as ds  # noqa: E402
from test_dashboard_store import serve  # noqa: E402

LIVE = os.path.join(ROOT, "templates", "dashboard", "live.html")
INDEX = os.path.join(ROOT, "templates", "dashboard", "index.html")

PORCELAIN = """worktree /home/user/projects/app
HEAD 1111111111111111111111111111111111111111
branch refs/heads/main

worktree /home/user/projects/app-feature-x
HEAD 2222222222222222222222222222222222222222
branch refs/heads/feature-x

worktree /home/user/projects/app-scratch
HEAD 3333333333333333333333333333333333333333
detached

worktree /home/user/projects/app.git
bare

worktree /home/user/projects/app-gone
HEAD 4444444444444444444444444444444444444444
branch refs/heads/old-work
locked in use by another tool
prunable gitdir file points to non-existent location
"""


class Res:
    def __init__(self, rc=0, out="", err=""):
        self.returncode, self.stdout, self.stderr = rc, out, err


class TestParse(unittest.TestCase):
    def test_every_entry_kind(self):
        rows = fl.parse_worktrees(PORCELAIN)
        self.assertEqual([r["path"] for r in rows], ["/home/user/projects/app", "/home/user/projects/app-feature-x",
                                                     "/home/user/projects/app-scratch", "/home/user/projects/app.git",
                                                     "/home/user/projects/app-gone"])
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
        rows = fl.parse_worktrees("worktree /home/user/my projects/app\nHEAD 5555555555555555555555555555555555555555\nbranch refs/heads/a b\n")
        self.assertEqual(rows[0]["path"], "/home/user/my projects/app")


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
    """ar-T4f fix round: a non-UTF-8 path or branch used to raise UnicodeDecodeError (a ValueError) out of the snapshot build."""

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
    """ar-T4f: a worktree .../agent-<id> belongs to the tm session whose Claude session(s) hold subagents/agent-<id>.jsonl."""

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
    """ar-T4f fix round 3: GET /api/harness runs git only for the sessions the snapshot shows, so a hidden tm-* pane (the poller's) spends none of the budget."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        t = os.path.realpath(self._tmp.name)
        inbox, proj = os.path.join(t, "inbox"), os.path.join(t, "projects")
        os.makedirs(inbox)
        os.makedirs(proj)
        json.dump({"tm-a": {"state": "idle", "idle_min": 1}}, open(os.path.join(inbox, "dashboard-live.json"), "w"))
        self.dirs = {n: os.path.join(t, n) for n in ("tm-a", "tm-a-poll")}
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
        self.assertEqual(self.asked, [self.dirs["tm-a"]])   # nothing is asked for tm-a-poll
        self.assertEqual(len(snap["sessions"][0]["worktrees"]), 5)
        self.assertFalse(snap["worktrees_partial"])

    def test_a_spent_budget_is_flagged_in_the_snapshot(self):
        snap = self.harness(0)
        self.assertEqual(snap["sessions"][0]["worktrees"], [])
        self.assertTrue(snap["worktrees_partial"])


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
    """ar-T4f: the root page (index.html) shows each session row only its own worktree, from GET /api/harness."""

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


if __name__ == "__main__":
    unittest.main()
