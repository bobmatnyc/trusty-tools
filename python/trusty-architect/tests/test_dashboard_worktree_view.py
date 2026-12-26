"""Root dashboard: the Worktrees view (dashboard_agentmeta, GET /api/harness `worktree_meta`, templates/dashboard/index.html).

Covers: the agent details read from agent-<id>.meta.json for the listed agent worktrees only (bounded read, cache by (size, mtime_ns), bounded cache),
the last event time per shown session, each failure arm (missing, unreadable, oversized, malformed, non-UTF-8, too deeply nested, wrong shape, wrong-typed fields, bad mtime)
giving fewer details and one deduplicated stderr line, the snapshot field, and the page: menu entry, entry assembly (tags, sort, dedup), collapsed and
expanded rows, the Sessions-view context (project, goal, goals, tasks, blockers, decisions), junk and null inputs, and the loading and failed states.
Synthetic data only; the real claude config and sessions are never read.
Test: tests/test_dashboard_worktree_view.py
"""
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from types import SimpleNamespace
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(ROOT, "scripts"))
sys.path.insert(0, HERE)
import dashboard_agentmeta as am  # noqa: E402
import dashboard_harness as dh  # noqa: E402
from test_dashboard_progress import FAKE  # noqa: E402

INDEX = os.path.join(ROOT, "templates", "dashboard", "index.html")
REPO = "/r/app"
E = lambda s: int(dh._iso(s))  # noqa: E731


def wt(name, **kw):
    p = REPO if name == "main" else REPO + "/.claude/worktrees/" + name
    return dict({"path": p, "branch": "b-" + name, "short": "1234567", "head": "1" * 40, "detached": False, "bare": False, "locked": False,
                 "prunable": False, "current": name == "main"}, **kw)


class Base(unittest.TestCase):
    def setUp(self):
        am._LOGGED.clear()
        am._memo.clear()
        self.tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.proj = os.path.join(self.tmp, "projects")
        os.makedirs(self.proj)
        self.sessions = [{"name": "tm-live", "current_session_id": "sid-1", "worktrees": [wt("main"), wt("agent-a1")],
                          "agent_worktrees": [dict(wt("agent-a1"), session_id="sid-1", era="current")]}]
        self.earlier = [{"repo": REPO, "worktrees": [dict(wt("agent-e1"), session_id="sid-0", tmux_session="tm-gone")]}]
        self.ev = [{"tmux_session": "tm-live", "session_id": "sid-1", "cwd": REPO, "ts": "2026-12-03T10:00:00Z"},
                   {"tmux_session": "tm-live", "session_id": "sid-1", "cwd": REPO, "ts": "2026-12-03T12:00:00Z"},
                   {"tmux_session": "tm-gone", "session_id": "sid-0", "cwd": REPO, "ts": "2026-12-03T11:00:00Z"}]

    def path(self, sid, aid, cwd=REPO):
        d = os.path.join(self.proj, dh.encode_cwd(cwd), sid, "subagents")
        os.makedirs(d, exist_ok=True)
        return os.path.join(d, "agent-%s.meta.json" % aid)

    def meta(self, sid, aid, body):
        p = self.path(sid, aid)
        with open(p, "wb") as f:
            f.write(body if isinstance(body, bytes) else json.dumps(body).encode())
        return p

    def run_it(self, sessions=None, earlier=None, ev=None):
        err = io.StringIO()
        with redirect_stderr(err):
            out = am.worktree_meta(self.proj, self.ev if ev is None else ev, self.sessions if sessions is None else sessions,
                                   self.earlier if earlier is None else earlier, ["tm-live"])
        return out, err.getvalue()


GOOD = {"agentType": "python-engineer", "description": "Backfill rule", "model": "opus", "finished": True, "toolUseId": "toolu_01", "spawnDepth": 1}


class TestAgentMeta(Base):
    def test_only_the_listed_agent_worktrees_are_read_and_only_four_fields_are_kept(self):
        self.meta("sid-1", "a1", GOOD)
        self.meta("sid-0", "e1", dict(GOOD, description="Old task"))
        self.meta("sid-1", "zz9", GOOD)   # a meta file no listed worktree owns
        out, err = self.run_it()
        self.assertEqual(sorted(out["agents"]), ["a1", "e1"])
        self.assertEqual(out["agents"]["a1"], {"agent_type": "python-engineer", "description": "Backfill rule", "model": "opus", "finished": True})
        self.assertEqual(out["agents"]["e1"]["description"], "Old task")
        self.assertEqual(err, "")
        json.dumps(out)

    def test_the_last_event_is_the_newest_row_of_a_shown_session_only(self):
        out, _ = self.run_it()
        self.assertEqual(out["last_event"], {"tm-live": E("2026-12-03T12:00:00Z")})   # tm-gone is not shown; rows with a bad time are skipped
        out, _ = self.run_it(ev=self.ev + [{"tmux_session": "tm-live", "ts": "nope"}, "junk", None])
        self.assertEqual(out["last_event"], {"tm-live": E("2026-12-03T12:00:00Z")})

    def test_the_description_is_one_line_and_redacted(self):
        self.meta("sid-1", "a1", dict(GOOD, description="line one\n  token=abc123 line two", agentType="x" * 300))
        a = self.run_it()[0]["agents"]["a1"]
        self.assertEqual(a["description"], "line one token=[redacted] line two")
        self.assertEqual(len(a["agent_type"]), 80)

    def test_an_unknown_session_reads_nothing_and_the_repo_dir_is_the_fallback(self):
        self.meta("sid-1", "a1", GOOD)
        s = [dict(self.sessions[0], agent_worktrees=[dict(self.sessions[0]["agent_worktrees"][0], session_id=None)])]
        self.assertEqual(self.run_it(sessions=s, earlier=[])[0]["agents"], {})
        out, _ = self.run_it(ev=[])   # no events row names the dir: the repo's encoded dir is tried
        self.assertEqual(sorted(out["agents"]), ["a1"])

    def test_a_read_is_bounded_and_cached_by_size_and_mtime(self):
        p = self.meta("sid-1", "a1", GOOD)
        opened = []

        def spy(path, mode="r"):
            opened.append(path)
            return open(path, mode)

        with mock.patch.object(am, "_open", spy):
            self.run_it(), self.run_it()
            self.assertEqual(len(opened), 1)   # the second snapshot is served from the cache
            self.meta("sid-1", "a1", dict(GOOD, description="Changed task"))
            os.utime(p, (1700000000, 1700000000))
            self.assertEqual(self.run_it()[0]["agents"]["a1"]["description"], "Changed task")
            self.assertEqual(len(opened), 2)

    def test_the_cache_is_bounded(self):
        for i in range(5):
            self.meta("sid-1", "a%d" % i, GOOD)
        s = [dict(self.sessions[0], agent_worktrees=[dict(wt("agent-a%d" % i), session_id="sid-1", era="current") for i in range(5)])]
        with mock.patch.object(am, "META_KEEP", 2):
            self.assertEqual(len(self.run_it(sessions=s, earlier=[])[0]["agents"]), 5)
            self.assertLessEqual(len(am._memo), 2)

    def test_the_number_of_lookups_is_bounded(self):
        s = [dict(self.sessions[0], agent_worktrees=[dict(wt("agent-a%d" % i), session_id="sid-1") for i in range(9)])]
        with mock.patch.object(am, "META_ROWS", 3):
            self.assertEqual(len(am._targets(s, [])), 3)


class TestFailureArms(Base):
    def one_line(self, expect, seen):
        """The reason is on stderr exactly once, and a second snapshot (the 4 s cache rebuilds) adds nothing."""
        out, err = seen
        self.assertEqual(out["agents"], {})
        self.assertEqual(err.count("\n"), 1, err)
        self.assertIn(expect, err)
        self.assertEqual(self.run_it(earlier=[])[1], "")

    def test_a_missing_file(self):
        self.one_line("has no meta file", self.run_it(earlier=[]))

    def test_malformed_json_and_non_utf8_bytes(self):
        self.meta("sid-1", "a1", b'{"agentType": ')
        self.one_line("not valid UTF-8 JSON", self.run_it(earlier=[]))
        am._LOGGED.clear()
        am._memo.clear()
        self.meta("sid-1", "a1", b'{"description": "\xff\xfe"}')
        self.one_line("not valid UTF-8 JSON", self.run_it(earlier=[]))

    def test_a_deeply_nested_file_under_the_cap_gives_no_details_and_one_line(self):
        # json.loads raises RecursionError, not ValueError, for ~16k nested "["; 16000 bytes is under META_MAX
        self.meta("sid-1", "a1", b"[" * 16000)
        self.assertLess(16000, am.META_MAX)
        self.one_line("not valid UTF-8 JSON", self.run_it(earlier=[]))

    def test_the_wrong_shape(self):
        self.meta("sid-1", "a1", [1, 2, 3])
        self.one_line("not a JSON object", self.run_it(earlier=[]))

    def test_an_oversized_file_is_not_read_at_all(self):
        self.meta("sid-1", "a1", dict(GOOD, description="x" * (am.META_MAX + 10)))
        with mock.patch.object(am, "_open", side_effect=AssertionError("an oversized file was opened")):
            self.one_line("larger than", self.run_it(earlier=[]))

    def test_a_file_that_grows_after_the_stat_is_cut_off(self):
        p = self.meta("sid-1", "a1", dict(GOOD, description="x" * (am.META_MAX + 10)))
        real = os.stat(p)
        small = SimpleNamespace(st_size=10, st_mtime_ns=real.st_mtime_ns)
        with mock.patch.object(am, "_stat", return_value=small):
            self.one_line("larger than", self.run_it(earlier=[]))

    def test_an_unreadable_file_is_not_cached(self):
        self.meta("sid-1", "a1", GOOD)
        with mock.patch.object(am, "_open", side_effect=PermissionError("denied")):
            self.one_line("cannot be read", self.run_it(earlier=[]))
        self.assertEqual(am._memo, {})
        self.assertEqual(sorted(self.run_it(earlier=[])[0]["agents"]), ["a1"])   # readable again, same mtime: served

    def test_a_file_that_cannot_be_examined(self):
        with mock.patch.object(am, "_stat", side_effect=PermissionError("denied")):
            self.one_line("cannot be examined", self.run_it(earlier=[]))

    def test_wrong_typed_fields_are_dropped(self):
        self.meta("sid-1", "a1", {"agentType": 5, "description": ["x"], "model": None, "finished": "yes"})
        out, err = self.run_it(earlier=[])
        self.assertEqual((out["agents"], err), ({}, ""))   # nothing usable: no entry
        self.meta("sid-1", "a1", {"agentType": "doc-writer", "description": 7, "finished": False})
        self.assertEqual(self.run_it(earlier=[])[0]["agents"]["a1"], {"agent_type": "doc-writer", "finished": False})

    def test_a_bad_mtime_serves_the_details_without_the_cache(self):
        p = self.meta("sid-1", "a1", GOOD)
        for bad in (-5, None, float("nan"), True):
            am._LOGGED.clear()
            opened = []
            st = SimpleNamespace(st_size=os.path.getsize(p), st_mtime_ns=bad)

            def spy(path, mode="r", _o=opened):
                _o.append(path)
                return open(path, mode)

            with mock.patch.object(am, "_stat", return_value=st), mock.patch.object(am, "_open", spy):
                (out, err), _again = self.run_it(earlier=[]), self.run_it(earlier=[])
            self.assertEqual(out["agents"]["a1"]["agent_type"], "python-engineer", bad)
            self.assertEqual((len(opened), err.count("no usable modification time")), (2, 1), bad)   # read both times; one line
            self.assertEqual(am._memo, {})

    def test_build_serves_worktree_meta_and_never_raises_on_a_corrupt_file(self):
        inbox = os.path.join(self.tmp, "inbox")
        os.makedirs(inbox)
        json.dump({"tm-live": {"state": "idle", "idle_min": 1}}, open(os.path.join(inbox, "dashboard-live.json"), "w"))
        open(os.path.join(inbox, "events.jsonl"), "w").write("\n".join(json.dumps(r) for r in self.ev) + "\n")
        self.meta("sid-1", "a1", b"\x00not json")
        self.meta("sid-1", "a2", GOOD)
        for aid in ("a1", "a2"):   # the subagent transcripts are what attribute an agent worktree to the session
            open(self.path("sid-1", aid).replace(".meta.json", ".jsonl"), "w").write("{}\n")
        rows = [wt("main"), wt("agent-a1"), wt("agent-a2")]
        err = io.StringIO()
        with redirect_stderr(err):
            snap = dh.build(inbox, self.proj, [], [], now=1792576800, worktrees={"tm-live": rows})
        self.assertEqual(sorted(snap["worktree_meta"]["agents"]), ["a2"])
        self.assertEqual(snap["worktree_meta"]["last_event"], {"tm-live": E("2026-12-03T12:00:00Z")})
        self.assertEqual(err.getvalue().count("not valid UTF-8 JSON"), 1)
        json.dumps(snap)


# ---- the page, run under node ----
DOM = FAKE + r"""
N.prototype.replaceChildren = function (...cs) { this.children = cs; this._t = ""; };
const bindOpen = (d, key, def) => { d.bound = [key, def]; };
const localTime = (iso) => "T:" + iso.slice(0, 10);
function addKV(dl, label, value, cls) {
  if (value == null || value === "" || (Array.isArray(value) && !value.length)) return null;
  dl.appendChild(el("dt", null, label));
  const dd = el("dd", cls || null);
  if (value instanceof N) dd.appendChild(value); else dd.textContent = txt(value);
  dl.appendChild(dd);
  return dd;
}
const num = (v) => { if (v == null || v === "") return null; const n = Number(v); return isFinite(n) ? n : null; };
const refRows = new Map(), revealed = [], revealRow = (r) => revealed.push(r);
const goalParked = (g) => !!(g && g.parked);
const kvOf = (row) => { const out = {}, dl = row.find((n) => n.className === "kv")[0]; for (let i = 0; i < dl.children.length; i += 2) out[dl.children[i].textContent] = dl.children[i + 1]; return out; };
"""
PAGE = open(INDEX, encoding="utf-8").read()
SRC_FROM, SRC_TO = PAGE.index("const wtRef = "), PAGE.index("function renderSession(")
BLOCK = PAGE[SRC_FROM:SRC_TO]
STATE = "\n".join(re.search(r"^\s*(function %s\(.*)$" % n, PAGE, re.M).group(1) for n in ("stateLabel", "stateClass", "goalIsDone"))
STATE += "\n" + re.search(r"^\s*(const setAside = .*)$", PAGE, re.M).group(1)   # #14005: the goal links read the ledger's status
REPO2 = "/r/other"
H = {
    "sessions": [
        {"name": "tm-b", "status": "working", "current_session_id": "s2",
         "worktrees": [{"path": REPO, "branch": "main", "short": "aaaaaaa"},
                       {"path": REPO + "/.claude/worktrees/feat-x", "branch": "feat-x", "short": "bbbbbbb", "current": True, "locked": True}],
         "agent_worktrees": [{"path": REPO + "/.claude/worktrees/agent-unk", "branch": "u", "short": "3", "era": None, "session_id": None},
                             {"path": REPO + "/.claude/worktrees/agent-old", "branch": "o", "short": "2", "era": "earlier", "session_id": "s1"},
                             {"path": REPO + "/.claude/worktrees/agent-new", "branch": "worktree-agent-new", "short": "1", "era": "current", "session_id": "s2"}]},
        {"name": "tm-a", "status": "waiting", "current_session_id": None, "worktrees": [{"path": REPO2, "branch": "main", "short": "ccccccc", "current": True}], "agent_worktrees": []},
    ],
    "earlier_agent_worktrees": [{"repo": REPO, "worktrees": [{"path": REPO + "/.claude/worktrees/agent-frm", "session_id": "s9", "tmux_session": "tm-gone"}]}],
    "former_sessions": [{"tmux_session": "tm-gone", "session_id": "s9", "session_ids": ["s9", "s8"], "last_event": 1780000000,
                         "orphan": {"reason": "running_at_restart", "text": "running at restart, not recovered", "stop_cause": "unexpected", "terminal_at": 1780000100},
                         "worktrees": [{"path": REPO + "/.claude/worktrees/agent-frm", "branch": "worktree-agent-frm", "short": "4", "detached": False, "locked": True, "session_id": "s9", "tmux_session": "tm-gone"}]}],
    "worktree_meta": {"agents": {"new": {"agent_type": "python-engineer", "description": "Backfill <rule>", "model": "opus", "finished": True},
                                 "frm": {"agent_type": "doc-writer", "description": "Old docs"}}, "last_event": {"tm-b": 1780000500}},
}


@unittest.skipUnless(shutil.which("node"), "node not installed")
class TestPage(unittest.TestCase):
    def node(self, body, src=BLOCK):
        js = DOM + STATE + "\n" + src + "\nconst out = {};\n" + body + "\nconsole.log(JSON.stringify(out));"
        r = subprocess.run(["node", "-e", js], capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout)

    def test_the_menu_section_and_wiring(self):
        self.assertRegex(PAGE, r'\{ key: "worktrees", label: "Worktrees", secs: \["sec-worktrees"\], arch: true, count: "n-worktrees", subs: \[\["open", "All", "n-worktrees"\]\] \}')
        self.assertRegex(PAGE, r'<details class="sec" id="sec-worktrees" data-arch-only data-cat="worktrees">')
        self.assertIn('bindOpen($("sec-worktrees"), "sec:worktrees", false);', PAGE)   # the open state persists like the Sessions section
        self.assertRegex(PAGE, r"renderSessions\);\n[^\n]*renderWorktrees\);\n[^\n]*renderAccounts\);")
        self.assertIn("worktreeEntries(d)", PAGE)   # the Worktrees view reads the same GET /api/harness reply as the Sessions rows
        self.assertNotIn("innerHTML", PAGE[PAGE.index("/* BEGIN worktreesView */"):PAGE.index("/* END worktreesView */")])

    def test_entries_have_the_right_tags_and_sort_order(self):
        got = self.node("out.v = worktreeEntries(%s).map((e) => [e.dir, e.tag, e.tmux, e.repo, e.agent_id]);" % json.dumps(H))["v"]
        self.assertEqual([r[0] for r in got], ["feat-x", "agent-new", "agent-old", "agent-unk", "agent-frm", "other"])   # repo, session, current < earlier < unknown < former, own line first
        self.assertEqual([r[1] for r in got], ["current", "current", "earlier", "unknown", "former", "current"])
        self.assertEqual([r[3] for r in got], [REPO] * 5 + [REPO2])   # a shown session's repo is its first worktree; a former one's comes from earlier_agent_worktrees
        self.assertEqual([r[4] for r in got], ["", "new", "old", "unk", "frm", ""])

    def test_a_worktree_is_listed_once_per_session(self):
        h = {"sessions": [{"name": "tm-a", "worktrees": [{"path": REPO, "current": True}], "agent_worktrees": [{"path": REPO + "/.claude/worktrees/agent-x"}] * 2},
                          {"name": "tm-b", "worktrees": [{"path": REPO, "current": True}], "agent_worktrees": []}]}
        got = self.node("out.v = worktreeEntries(%s).map((e) => [e.tmux, e.dir]);" % json.dumps(h))["v"]
        self.assertEqual(got, [["tm-a", "app"], ["tm-a", "agent-x"], ["tm-b", "app"]])

    def test_the_collapsed_row_and_the_expanded_sections(self):
        body = """
const es = worktreeEntries(%s), ctx = { session: () => null, items: () => [], goals: () => [] };
const row = (dir) => worktreeRowEl(es.find((e) => e.dir === dir), ctx);
const sumOf = (r) => r.children[0].children.map((c) => [c.className, c.textContent]);
out.cur = sumOf(row("agent-new")); out.former = sumOf(row("agent-frm")); out.earlier = sumOf(row("agent-old"));
out.kv = Object.fromEntries(Object.entries(kvOf(row("agent-new"))).map(([k, v]) => [k, v.textContent]));
out.fkv = Object.fromEntries(Object.entries(kvOf(row("agent-frm"))).map(([k, v]) => [k, v.textContent]));
out.own = Object.keys(kvOf(row("feat-x")));
out.okv = Object.fromEntries(Object.entries(kvOf(row("feat-x"))).map(([k, v]) => [k, v.textContent]));
out.cls = [row("agent-new").className, row("agent-frm").className, row("other").className];
out.bound = row("agent-new").bound;
""" % json.dumps(H)
        got = self.node(body)
        self.assertEqual(got["cur"], [["title name", "agent-new"], ["chip", "worktree-agent-new"], ["chip proj", "app"], ["chip", "tm-b"], ["state st-working", "current"]])
        self.assertEqual(got["earlier"][-1], ["state st-working", "earlier session"])
        self.assertEqual(got["former"], [["title name", "agent-frm"], ["chip", "worktree-agent-frm"], ["chip proj", "app"], ["chip", "tm-gone"], ["state st-inactive", "former session · not recovered"]])
        self.assertEqual(got["kv"], {"Path": REPO + "/.claude/worktrees/agent-new", "Branch": "worktree-agent-new", "State": "in use", "Repo": REPO, "Agent": "new",
                                     "Agent type": "python-engineer", "Task": "Backfill <rule>", "Model": "opus", "Finished": "yes", "tmux session": "tm-b",
                                     "Claude session": "s2", "Session": "current", "Session state": "Working", "Last event": "T:2026-05-28"})
        self.assertEqual(got["fkv"]["Session state"], "running at restart, not recovered  ·  stop cause unexpected  ·  ended T:2026-05-28")
        self.assertEqual((got["fkv"]["Claude sessions"], got["fkv"]["Session"], got["fkv"]["Task"], got["fkv"]["State"]), ("s9, s8", "former session", "Old docs", "locked"))   # locked comes from the earlier row
        self.assertNotIn("Finished", got["fkv"])   # no `finished` in that meta: not shown, never guessed
        self.assertEqual([k for k in got["own"] if k.startswith("Agent")], [])   # a session's own worktree has no agent section
        self.assertEqual(got["okv"]["State"], "locked")
        self.assertEqual(got["cls"], ["item sess working", "item sess inactive", "item sess waiting"])
        self.assertEqual(got["bound"], ["wt:tm-b|%s/.claude/worktrees/agent-new" % REPO, False])   # open state is remembered per (session, worktree)

    def test_the_session_context_reuses_the_sessions_view_data(self):
        body = """
const es = worktreeEntries(%s);
const doc = { name: "tm-b", status: "waiting", project: "trusty-tools", goal: "G07 · Fleet" };
const items = { T: [{ id: "T01", title: "Write the view" }], A: [{ id: "B02" }], D: [{ id: "D03", title: "Which sort?" }] };
const ctx = { session: (n) => (n === "tm-b" ? doc : null), items: (s, k) => items[k], goals: () => [{ id: "G07", title: "Fleet", parked: true }] };
const r = worktreeRowEl(es.find((e) => e.dir === "agent-new"), ctx), kv = kvOf(r);
out.kv = Object.fromEntries(Object.entries(kv).map(([k, v]) => [k, v.textContent]));
out.state = kv["Session state"].textContent;
out.jumps = Object.fromEntries(["Goals", "Tasks", "Blockers", "Decisions"].map((k) => [k, kv[k].children.map((b) => [b.className, b.textContent, b.attrs["aria-label"]])]));
refRows.set("T01", "row-T01"); kv.Tasks.children[0].listeners.click(); out.revealed = revealed;
const f = kvOf(worktreeRowEl(es.find((e) => e.dir === "agent-frm"), ctx));
out.former = Object.keys(f).filter((k) => ["Project", "Goal", "Goals", "Tasks", "Blockers", "Decisions"].includes(k));
""" % json.dumps(H)
        got = self.node(body)
        self.assertEqual((got["kv"]["Project"], got["kv"]["Goal"], got["state"]), ("trusty-tools", "G07 · Fleet", "Waiting"))   # the Sessions view's status wins over the snapshot's
        self.assertEqual(got["jumps"], {"Goals": [["jump", "G07 · Fleet (parked)", "Show goal G07"]], "Tasks": [["jump", "T01 · Write the view", "Show task T01"]],
                                        "Blockers": [["jump", "B02 · B02", "Show blocker B02"]], "Decisions": [["jump", "D03 · Which sort?", "Show decision D03"]]})
        self.assertEqual(got["revealed"], ["row-T01"])
        self.assertEqual(got["former"], [])   # no store data for a former session: nothing invented

    def test_junk_and_null_input_gives_fewer_entries_never_an_error(self):
        junk = {"sessions": [None, 5, "x", {"name": 7, "worktrees": "x"}, {"name": "tm", "worktrees": [None, {"path": 5}, {"path": "/r", "current": True}],
                                                                           "agent_worktrees": [None, 3, {"path": "/r/.claude/worktrees/agent-a", "era": 9, "session_id": {}}]}],
                "former_sessions": [None, {"worktrees": [{"path": "/r/.claude/worktrees/agent-q", "last_event": "x"}], "orphan": "x", "session_ids": "x"}, {"worktrees": 5}],
                "earlier_agent_worktrees": [None, {"worktrees": None}, {"repo": 3, "worktrees": [None, {"path": "/z"}]}],
                "worktree_meta": {"agents": {"a": 5, "constructor": {}, "q": []}, "last_event": []}}
        body = """
for (const h of [null, undefined, 5, "x", [], {}, %s, { worktree_meta: null, sessions: {} }]) {
  const es = worktreeEntries(h);
  es.forEach((e) => { const r = worktreeRowEl(e, { session: () => ({ project: {}, goal: null, status: 7 }), items: () => [], goals: () => [] }); worktreeTag(e); evTime(e.last_event); });
  (out.n = out.n || []).push(es.length);
}
out.dirs = worktreeEntries(%s).map((e) => [e.dir, e.tag, e.agent_id, e.meta]);
""" % (json.dumps(junk), json.dumps(junk))
        got = self.node(body)
        self.assertEqual(got["n"], [0, 0, 0, 0, 0, 0, 3, 0])
        self.assertEqual(got["dirs"], [["r", "current", "", None], ["agent-a", "unknown", "a", None], ["agent-q", "former", "q", None]])

    def test_the_view_shows_loading_failed_empty_and_survives_a_bad_row(self):
        stub = r"""
const nodes = {}, $ = (id) => nodes[id] || (nodes[id] = Object.assign(el("div"), { hidden: false, title: "" }));
let wtEntries = [], wtState = "loading", sessions = [], fleet = null;
const managedRows = () => [{ name: "tm-b", get project() { throw new Error("boom"); } }], navLists = {}, nl = (c) => navLists[c] || (navLists[c] = {});
const sessionItems = () => [], warned = [];
console.warn = (m) => warned.push(m);
const state = () => [$("n-worktrees").textContent, $("worktrees-empty").hidden, $("worktrees-empty").textContent, $("worktrees-rows").children.length];
"""
        body = """
renderWorktrees(); out.loading = state();
wtState = "failed"; renderWorktrees(); out.failed = state();
wtState = "ok"; renderWorktrees(); out.empty = state();
wtEntries = worktreeEntries(%s); renderWorktrees(); out.ok = state(); out.sum = $("worktrees-sum").textContent; out.warned = warned;
out.search = navLists.worktrees.open.map((r) => r.id);
""" % json.dumps(H)
        got = self.node(body, src=stub + BLOCK)   # BLOCK runs through renderWorktrees
        self.assertEqual(got["loading"], ["·", False, "Loading…", 0])
        self.assertEqual(got["failed"], ["!", False, "Could not load the worktrees. They load again every 15 seconds.", 0])
        self.assertEqual((got["empty"][0], got["empty"][1], got["empty"][3]), ("0", False, 0))
        self.assertEqual((got["ok"][0], got["ok"][1], got["ok"][3]), ("6", True, 2))   # the four tm-b rows throw on their context and are skipped; the other two render
        self.assertEqual(len(got["warned"]), 4)
        self.assertEqual(got["sum"], "6 worktrees · 3 current · 1 earlier · 1 former")
        self.assertEqual(got["search"], ["feat-x", "agent-new", "agent-old", "agent-unk", "agent-frm", "other"])


if __name__ == "__main__":
    unittest.main()
