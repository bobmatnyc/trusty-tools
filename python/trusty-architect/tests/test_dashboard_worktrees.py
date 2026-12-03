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
import unittest
from contextlib import redirect_stderr

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(ROOT, "scripts"))
import dashboard_fleet as fl  # noqa: E402
import dashboard_harness as dh  # noqa: E402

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


class TestCollect(unittest.TestCase):
    def setUp(self):
        fl._WT_LOGGED.clear()
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = os.path.realpath(self._tmp.name)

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

    def test_the_drawer_shows_only_the_sessions_own_worktree(self):
        src = open(LIVE, encoding="utf-8").read()
        for needle in ("function worktreesView(h)", "wt: s.worktrees || []", "worktreesView(h) + \"</div>\"", "w.current"):
            self.assertIn(needle, src)
        # owner ruling: no repo-wide count, no other worktrees, no flags
        for gone in ("Worktrees (", ">this session<", "prunable", 'class="wf"'):
            self.assertNotIn(gone, src)

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_drawer_renders_current_row_path_and_branch_or_detached_sha(self):
        src = open(LIVE, encoding="utf-8").read()
        a = src.index("function worktreesView(h)")
        b = src.index("function harnessView(h)")
        rows = [
            {"path": "/w/app", "branch": "main", "short": "1111111", "detached": False, "bare": False, "current": False},
            {"path": "/w/app-x", "branch": None, "short": "2222222", "detached": True, "bare": False, "current": True},
        ]
        script = ("const esc = (v) => String(v);\n" + src[a:b] + "\nconst h = {wt: %s};\n" % json.dumps(rows) +
                  "console.log(JSON.stringify([worktreesView(h), worktreesView({wt: [%s]}), worktreesView({})]));" % json.dumps(rows[0]))
        r = subprocess.run(["node", "-e", script], capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        cur, none1, none2 = json.loads(r.stdout)
        self.assertIn("/w/app-x", cur)
        self.assertIn("detached 2222222", cur)
        self.assertNotIn("/w/app<", cur)
        self.assertEqual((none1, none2), ("", ""))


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
const bindOpen = () => {};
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
        self.assertEqual(self.src.count("function worktreeEl"), 1)
        self.assertEqual(self.src.count("setInterval(pollWt, 15000)"), 1)
        # owner ruling: no repo-wide count chip and no list of the other worktrees
        self.assertNotIn("worktreesEl", self.src)
        self.assertNotIn('"wt "', self.src)
        self.assertNotIn("Worktrees (", self.src)

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_row_shows_path_and_branch_or_detached_sha_and_nothing_else(self):
        a = self.src.index("function worktreeEl")
        b = self.src.index("function renderSession(")
        fn = self.src[a:b]
        wt = {
            "tm-a": {"path": "/w/app", "branch": "main", "short": "1111111", "detached": False, "bare": False, "current": True},
            "tm-d": {"path": "/w/app-x", "branch": None, "short": "2222222", "detached": True, "bare": False, "current": True},
        }
        script = NODE_HARNESS % (json.dumps(wt), fn,
                                 'out.a = flat(worktreeEl({name: "tm-a", id: "a"})); out.d = flat(worktreeEl({name: "tm-d", id: "d"})); '
                                 'out.none = worktreeEl({name: "tm-none", id: "n"});')
        r = subprocess.run(["node", "-e", script], capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        got = json.loads(r.stdout)
        self.assertIn("/w/app", got["a"])
        self.assertIn("main", got["a"])
        self.assertIn("/w/app-x", got["d"])
        self.assertIn("detached 2222222", got["d"])
        self.assertNotIn("this session", got["a"])
        self.assertIsNone(got["none"])   # no current row (no git repo): nothing shown


if __name__ == "__main__":
    unittest.main()
