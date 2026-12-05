"""Live view: agent worktrees of sessions that are no longer a shown row (dashboard_fleet, GET /api/harness `earlier_agent_worktrees`).

Covers: owner from an events row (tmux name, Claude session id, last event time), the subagent-file fallback when no events row names
the owner, the exclusions (a worktree a shown row lists, non-agent worktrees, agent worktrees no session owns, prunable ones), the snapshot field,
each failure arm (unreadable projects dir, missing subagents dir, bad mtime, non-UTF-8 name) giving fewer rows or a null time and one
stderr line, and both pages' rendering (root page and Live). Synthetic data only.
Test: tests/test_dashboard_earlier_worktrees.py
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
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(ROOT, "scripts"))
import dashboard_fleet as fl  # noqa: E402
import dashboard_harness as dh  # noqa: E402

LIVE = os.path.join(ROOT, "templates", "dashboard", "live.html")
INDEX = os.path.join(ROOT, "templates", "dashboard", "index.html")
REPO = "/r/app"
T1, T2 = "2026-12-03T10:00:00Z", "2026-12-03T11:30:00Z"
E1, E2 = int(dh._iso(T1)), int(dh._iso(T2))


def wt(name):
    p = REPO if name == "main" else REPO + "/.claude/worktrees/" + name
    return {"path": p, "branch": "b-" + name, "short": "1234567", "head": "1" * 40, "detached": False, "bare": False, "current": name == "main"}


def agent_file(proj, sid, agent, cwd=REPO, mtime=None):
    d = os.path.join(proj, dh.encode_cwd(cwd), sid, "subagents")
    os.makedirs(d, exist_ok=True)
    p = os.path.join(d, "agent-%s.jsonl" % agent)
    open(p, "w").write("{}\n")
    if mtime:
        os.utime(p, (mtime, mtime))


class Base(unittest.TestCase):
    def setUp(self):
        fl._WT_LOGGED.clear()
        self.tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.proj = os.path.join(self.tmp, "projects")
        os.makedirs(self.proj)
        self.rows = [wt(n) for n in ("main", "agent-old111", "agent-old222", "agent-live11", "agent-orphan", "agent-nofile", "DE-3106-round3")]
        self.shown = [{"name": "tm-live", "worktrees": self.rows, "agent_worktrees": [wt("agent-live11")]}]
        # tm-gone ran in this repo and is not shown: sid-g1 spawned old111; sid-g2 (after /clear) spawned old222
        agent_file(self.proj, "sid-g1", "old111")
        agent_file(self.proj, "sid-g2", "old222")
        self.ev = [{"tmux_session": "tm-gone", "session_id": "sid-g1", "cwd": REPO, "ts": T1},
                   {"tmux_session": "tm-gone", "session_id": "sid-g2", "cwd": REPO, "ts": T2},
                   {"tmux_session": "tm-live", "session_id": "sid-l1", "cwd": REPO, "ts": T2}]

    def run_it(self, ev=None, sessions=None):
        err = io.StringIO()
        with redirect_stderr(err):
            out = fl.earlier_agent_worktrees(self.proj, self.ev if ev is None else ev, self.shown if sessions is None else sessions)
        return out, err.getvalue()


def by_leaf(out):
    return {w["path"].rsplit("/", 1)[1]: w for g in out for w in g["worktrees"]}


class TestAttribution(Base):
    def test_a_former_sessions_agent_worktrees_are_listed_with_owner_and_time(self):
        out, err = self.run_it()
        self.assertEqual([g["repo"] for g in out], [REPO])
        got = by_leaf(out)
        self.assertEqual(sorted(got), ["agent-old111", "agent-old222"])   # not live11 (shown), orphan/nofile (nobody's), DE-3106 (not an agent)
        self.assertEqual((got["agent-old111"]["tmux_session"], got["agent-old111"]["session_id"], got["agent-old111"]["last_event"], got["agent-old111"]["last_event_from"]),
                         ("tm-gone", "sid-g1", E1, "events"))
        self.assertEqual((got["agent-old222"]["session_id"], got["agent-old222"]["last_event"]), ("sid-g2", E2))
        self.assertEqual([w["path"].rsplit("/", 1)[1] for w in out[0]["worktrees"]], ["agent-old222", "agent-old111"])   # newest first
        self.assertEqual(err, "")
        json.dumps(out)

    def test_a_locked_worktree_says_so(self):   # the Worktrees view shows the locked state of a former session's worktree
        self.rows[1]["locked"] = True
        got = by_leaf(self.run_it()[0])
        self.assertEqual((got["agent-old111"]["locked"], got["agent-old222"]["locked"]), (True, False))

    def test_no_event_row_falls_back_to_the_subagent_file(self):
        agent_file(self.proj, "sid-x9", "orphan", mtime=1700000000)
        out, err = self.run_it(ev=[])
        got = by_leaf(out)
        self.assertEqual(sorted(got), ["agent-old111", "agent-old222", "agent-orphan"])
        w = got["agent-orphan"]
        self.assertEqual((w["tmux_session"], w["session_id"], w["last_event"], w["last_event_from"]), (None, "sid-x9", 1700000000, "subagent_file"))
        self.assertEqual(got["agent-old111"]["tmux_session"], None)

    def test_an_event_cwd_in_the_agent_worktree_names_its_owner(self):
        ev = self.ev + [{"tmux_session": "tm-gone", "session_id": "sid-g3", "cwd": REPO + "/.claude/worktrees/agent-nofile", "ts": T2}]
        got = by_leaf(self.run_it(ev=ev)[0])
        self.assertEqual((got["agent-nofile"]["tmux_session"], got["agent-nofile"]["session_id"]), ("tm-gone", "sid-g3"))

    def test_exclusions_a_shown_row_other_repos_and_the_current_row(self):
        self.rows[1]["current"] = True   # old111 is a shown session's own checkout
        got = by_leaf(self.run_it()[0])
        self.assertEqual(sorted(got), ["agent-old222"])
        self.rows[1]["current"] = False
        self.rows[2]["prunable"] = True   # git lists it, the directory is gone: nothing to clean up
        self.assertEqual(sorted(by_leaf(self.run_it()[0])), ["agent-old111"])
        self.assertEqual(fl.earlier_agent_worktrees(self.proj, self.ev, []), [])
        self.assertEqual(fl.earlier_agent_worktrees(self.proj, self.ev, [{"name": "tm-x", "worktrees": [], "agent_worktrees": []}]), [])

    def test_build_serves_the_field_and_keeps_the_existing_ones(self):
        inbox = os.path.join(self.tmp, "inbox")
        os.makedirs(inbox)
        json.dump({"tm-live": {"state": "idle", "idle_min": 1}}, open(os.path.join(inbox, "dashboard-live.json"), "w"))
        with open(os.path.join(inbox, "events.jsonl"), "w") as f:
            for r in self.ev:
                f.write(json.dumps(r) + "\n")
        snap = dh.build(inbox, self.proj, [], [], now=1792576800, worktrees={"tm-live": self.rows})
        self.assertEqual(sorted(by_leaf(snap["earlier_agent_worktrees"])), ["agent-old111", "agent-old222"])
        self.assertEqual(len(snap["sessions"][0]["worktrees"]), 7)
        self.assertIn("agent_worktrees", snap["sessions"][0])
        self.assertIn("worktrees_partial", snap)
        json.dumps(snap)


class TestFailureArms(Base):
    def test_unreadable_projects_dir_gives_fewer_rows_and_one_line(self):
        def boom(p):
            raise PermissionError(p)
        with mock.patch.object(fl, "_scandir", boom):
            out, err = self.run_it(ev=[])
            out2, err2 = self.run_it(ev=[])
        self.assertEqual(out, [])
        self.assertEqual(out2, [])
        self.assertEqual(err.count("\n"), 1)
        self.assertIn("cannot be listed", err)
        self.assertEqual(err2, "")   # deduplicated across the 4 s cache rebuilds

    def test_missing_subagents_dir_gives_fewer_rows_and_one_line(self):
        shutil.rmtree(os.path.join(self.proj, dh.encode_cwd(REPO), "sid-g1", "subagents"))
        out, err = self.run_it()
        self.assertEqual(sorted(by_leaf(out)), ["agent-old222"])
        self.assertEqual(err.count("\n"), 1)
        self.assertIn("no readable subagents directory", err)

    def test_a_bad_mtime_keeps_the_row_with_a_null_time_and_one_line(self):
        agent_file(self.proj, "sid-x9", "orphan")
        for bad in (OSError("gone"), float("nan")):
            fl._WT_LOGGED.clear()
            res = mock.Mock(st_mtime=bad) if isinstance(bad, float) else None
            with mock.patch.object(fl, "_stat", (lambda p: res) if res else mock.Mock(side_effect=bad)):
                out, err = self.run_it(ev=[])
            w = by_leaf(out)["agent-orphan"]
            self.assertEqual((w["session_id"], w["last_event"], w["last_event_from"]), ("sid-x9", None, None))
            self.assertEqual(err.count("\n"), 1)
            self.assertEqual(err.count("no usable modification time"), 1)
            json.dumps(out)

    def test_a_non_utf8_directory_name_is_skipped_with_one_line(self):
        bad = os.fsdecode(b"sid-\xff")   # a surrogate-escaped name, as os.scandir yields it on Linux
        real = os.scandir

        def scan(p):
            if p.endswith(dh.encode_cwd(REPO)):
                class E:
                    def __init__(s, n):
                        s.name = n
                    def is_dir(s):
                        return True
                    def stat(s):
                        return os.stat(self.proj)
                class It(list):
                    def __enter__(s):
                        return s
                    def __exit__(s, *a):
                        return False
                return It([E(bad), E("sid-g1")])
            return real(p)
        with mock.patch.object(fl, "_scandir", scan):
            out, err = self.run_it(ev=[])
        self.assertEqual(sorted(by_leaf(out)), ["agent-old111"])
        self.assertEqual(err.count("non-UTF-8"), 1)
        json.dumps(out).encode("utf-8")
        self.assertNotIn("\udcff", json.dumps(out, ensure_ascii=False))

    def test_bad_event_rows_are_ignored(self):
        bad = [None, "x", {"tmux_session": 1, "session_id": "sid-g1", "cwd": REPO}, {"tmux_session": "tm-gone", "session_id": "../sid-g1", "cwd": REPO},
               {"tmux_session": "tm-gone", "session_id": "sid-g1", "cwd": 5}, {"tmux_session": "tm-gone", "session_id": "sid-g1", "cwd": REPO, "ts": 7}]
        out, _ = self.run_it(ev=bad)
        self.assertEqual(sorted(by_leaf(out)), ["agent-old111", "agent-old222"])   # via the repo-dir fallback

    def test_non_text_session_id_rows_are_ignored(self):   # #12663: a missing or non-text session_id skips the row, never raises
        bad = [{"tmux_session": "tm-gone", "session_id": v, "cwd": REPO, "ts": T1} for v in (None, 7, ["sid-g1"], {"sid": "sid-g1"})]
        out, _ = self.run_it(ev=bad)
        self.assertEqual(sorted(by_leaf(out)), ["agent-old111", "agent-old222"])   # via the repo-dir fallback
        self.assertEqual([fl._ok_name(v) for v in ("sid-g1", "../x", "", "\udcff")], [True, False, False, False])   # text: unchanged


NODE = """
const txt = (v) => (v == null ? "" : String(v));
const esc = (v) => String(v == null ? "" : v).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
const bound = [];
const bindOpen = (d, key, def) => bound.push([key, def]);
const localTime = (iso) => "T:" + iso;
const shortDate = (iso) => "S:" + iso;
function el(tag, cls, text) { const n = {tag, cls: cls || "", text: text == null ? "" : String(text), kids: []}; n.append = (...k) => n.kids.push(...k); n.appendChild = (k) => n.kids.push(k); return n; }
const flat = (n) => [n.text].concat(n.kids.map(flat)).join("|");
%s
const out = {};
%s
console.log(JSON.stringify(out));
"""
DATA = [{"tmux_session": "tm-gone", "session_id": "sid-g1-long-id", "session_ids": ["sid-g1-long-id", "sid-g0"], "session_count": 2, "last_event": 1796292000,
         "orphan": {"reason": "running_at_restart", "text": "running at restart, not recovered", "state": "decommissioned", "stop_cause": "unexpected", "terminal_at": 1796295000},
         "worktrees": [{"path": "/w/app/.claude/worktrees/agent-a1<b>", "branch": "feature-1", "short": "1111111", "detached": False, "tmux_session": "tm-gone", "session_id": "sid-g1-long-id", "last_event": 1796292000}]},
        {"tmux_session": None, "session_id": "sid-x9", "session_ids": ["sid-x9"], "session_count": 1, "last_event": None,
         "orphan": {"reason": "unknown", "text": "unknown", "state": None, "stop_cause": None, "terminal_at": None},
         "worktrees": [{"path": "/w/app/.claude/worktrees/agent-b2", "branch": None, "short": "2222222", "detached": True, "tmux_session": None, "session_id": "sid-x9", "last_event": None}]}]
JUNK = [None, {"tmux_session": "t", "worktrees": "x"}, {"tmux_session": "t", "worktrees": [None, {"branch": "no-path"}]}]


@unittest.skipUnless(shutil.which("node"), "node not installed")
class TestPages(unittest.TestCase):
    def node(self, fn, body):
        r = subprocess.run(["node", "-e", NODE % (fn, body)], capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout)

    def test_root_page_lists_per_repo_escaped_and_persists_open_state(self):
        src = open(INDEX, encoding="utf-8").read()
        self.assertIn('bindOpen(d, "swt:earlier", false)', src)
        self.assertIn("earlierWorktreesEl(", src)
        self.assertIn("d.former_sessions", src)
        a, b = src.index("const wtRef = "), src.index("function renderSession(")
        got = self.node(src[a:b], 'out.v = flat(earlierWorktreesEl(%s)); out.bound = bound.slice(); out.none = earlierWorktreesEl([]); out.junk = earlierWorktreesEl(%s);' % (json.dumps(DATA), json.dumps(JUNK)))
        self.assertIn("Former sessions' agent worktrees (2) \u00b7 2 former sessions", got["v"])
        self.assertIn("sessions sid-g1-long-id, sid-g0", got["v"])
        self.assertIn("running at restart, not recovered", got["v"])
        self.assertIn("stop cause unexpected", got["v"])
        self.assertIn("ended T:", got["v"])
        self.assertIn("agent-a1<b>", got["v"])   # text node: never markup
        self.assertIn("tm-gone", got["v"])
        self.assertIn("last event T:", got["v"])
        self.assertIn("tmux session unknown", got["v"])
        self.assertIn("detached 2222222", got["v"])
        self.assertEqual(got["bound"], [["swt:earlier", False]])
        self.assertIsNone(got["none"])
        self.assertIsNone(got["junk"])

    def test_live_page_lists_per_repo_escaped_in_a_panel_tab(self):
        src = open(LIVE, encoding="utf-8").read()
        for needle in ('data-tab="wt"', "function sideWorktrees(snap)", "snap.former_sessions", "Former sessions"):
            self.assertIn(needle, src)
        a, b = src.index("function evWhen("), src.index("async function loadDiff(")
        got = self.node("const kt = (n) => String(n);\n" + src[src.index("function wtRow("):src.index("function worktreesView(")] + src[a:b], 'out.v = sideWorktrees({former_sessions: %s}); out.none = sideWorktrees({}); out.junk = sideWorktrees({former_sessions: %s});' % (json.dumps(DATA), json.dumps(JUNK)))
        self.assertIn("agent-a1&lt;b&gt;", got["v"])
        self.assertNotIn("agent-a1<b>", got["v"])   # the raw markup never reaches the HTML string
        self.assertIn("tm-gone", got["v"])
        self.assertIn("sid-g1-long-id", got["v"])
        self.assertIn("tmux session unknown", got["v"])
        self.assertIn("last event S:2026-12-0", got["v"])
        self.assertIn("sessions sid-g1-long-id, sid-g0", got["v"])
        self.assertIn("running at restart, not recovered", got["v"])
        self.assertIn("No former sessions", got["none"])
        self.assertIn("No former sessions", got["junk"])


if __name__ == "__main__":
    unittest.main()
