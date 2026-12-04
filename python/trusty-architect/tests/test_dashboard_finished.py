"""Live view: finished subagents per session (dashboard_finished, GET /api/harness `finished_agents` and `earlier_finished_agents`).

Covers: every Claude session id a session had (so pre-/clear agents appear), running agents left out, newest first and the FIN_CAP cap with
the full total, the fields derived from the meta file and the transcript tail (type, task, finish time, context, tokens only for a file read
whole), the worktree cross-reference (exists, removed, unknown) without a git call, the earlier-sessions list, the snapshot fields, each failure
arm (unreadable or missing dir, malformed lines, non-UTF-8 bytes, unreadable transcript, bad mtime, malformed meta, non-UTF-8 session id, stat
failure) giving fewer entries or fewer fields and one stderr line, and both pages' rendering. Synthetic data only.
Test: tests/test_dashboard_finished.py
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
import dashboard_finished as fin  # noqa: E402
import dashboard_harness as dh  # noqa: E402

LIVE = os.path.join(ROOT, "templates", "dashboard", "live.html")
INDEX = os.path.join(ROOT, "templates", "dashboard", "index.html")
REPO = "/r/app"
D = dh.encode_cwd(REPO)
NO_IDX = fin.worktree_index([])


def wt(name):
    return {"path": REPO if name == "main" else REPO + "/.claude/worktrees/" + name, "branch": "b", "short": "1234567", "head": "1" * 40,
            "detached": False, "bare": False, "current": name == "main"}


def rec(ts, usage=None, rid=None, kind="assistant"):
    r = {"type": kind, "timestamp": ts, "uuid": "u" + ts}
    if usage:
        r["message"] = {"role": "assistant", "usage": usage}
        r["requestId"] = rid
    return json.dumps(r)


class Base(unittest.TestCase):
    def setUp(self):
        fin._LOGGED.clear()
        fin._memo.clear()
        self.tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.proj = os.path.join(self.tmp, "projects")

    def agent(self, sid, aid, lines=None, meta=None, mtime=None, raw=None, d=D):
        base = os.path.join(self.proj, d, sid, "subagents")
        os.makedirs(base, exist_ok=True)
        p = os.path.join(base, "agent-%s.jsonl" % aid)
        with open(p, "wb") as f:
            f.write(raw if raw is not None else ("\n".join(lines or ["{}"]) + "\n").encode("utf-8"))
        if meta is not None:
            json.dump(meta, open(p[:-6] + ".meta.json", "w"))
        if mtime:
            os.utime(p, (mtime, mtime))
        return p

    def run_it(self, pairs, running=(), idx=NO_IDX):
        err = io.StringIO()
        with redirect_stderr(err):
            out = fin.finished_agents(self.proj, pairs, set(running), idx)
        return out, err.getvalue()


class TestCollection(Base):
    def test_a_session_lists_the_agents_of_every_session_id_it_had(self):
        self.agent("sid-old", "aaa111", mtime=1700000100)   # before /clear or a tm fleet restart
        self.agent("sid-new", "bbb222", mtime=1700000200)
        self.agent("sid-new", "runnin1gXXXX", mtime=1700000300)
        ev = [{"tmux_session": "tm-a", "session_id": "sid-old", "cwd": REPO}, {"tmux_session": "tm-a", "session_id": "sid-new", "cwd": REPO + "/.claude/worktrees/agent-x"},
              {"tmux_session": "tm-b", "session_id": "sid-b", "cwd": REPO}]
        pairs = dh.session_sid_dirs(ev, ["tm-a", "tm-b", "tm-z"])
        self.assertEqual(pairs["tm-a"], {("sid-old", D), ("sid-new", D)})   # a worktree cwd folds into the repo's dir
        self.assertNotIn("tm-z", pairs)
        out, err = self.run_it(pairs["tm-a"], running={"runnin1g"})   # the Subagents list shows the 8-character id
        self.assertEqual([i["id"] for i in out["items"]], ["bbb222", "aaa111"])   # newest first, the running one left out
        self.assertEqual((out["total"], out["items"][0]["session_id"], err), (2, "sid-new", ""))
        self.assertEqual(self.run_it(set())[0], {"total": 0, "items": []})
        json.dumps(out)

    def test_the_cap_keeps_the_newest_and_the_total_counts_all(self):
        for i in range(fin.FIN_CAP + 5):
            self.agent("s1", "a%03d" % i, mtime=1700000000 + i)
        out, _ = self.run_it({("s1", D)})
        self.assertEqual((out["total"], len(out["items"])), (fin.FIN_CAP + 5, fin.FIN_CAP))
        self.assertEqual(out["items"][0]["id"], "a%03d" % (fin.FIN_CAP + 4))
        self.assertEqual(out["items"][-1]["id"], "a005")

    def test_fields_come_from_the_meta_file_and_the_transcript(self):
        lines = [rec("2026-12-03T10:00:00.100Z", {"output_tokens": 5, "input_tokens": 100}, "r1"),
                 rec("2026-12-03T10:00:01.000Z", {"output_tokens": 7, "input_tokens": 100, "cache_read_input_tokens": 1500, "cache_creation_input_tokens": 400}, "r1"),   # streamed repeat: last wins
                 rec("2026-12-03T10:05:00.000Z", {"output_tokens": 30, "input_tokens": 200, "cache_read_input_tokens": 2000}, "r2"),
                 rec("2026-12-03T10:06:00.000Z", kind="attachment")]
        self.agent("s1", "ccc333", lines, {"agentType": "code-critic", "description": "Review <b>x</b>", "finished": True}, mtime=1700000000)
        it = self.run_it({("s1", D)})[0]["items"][0]
        self.assertEqual((it["type"], it["task"]), ("code-critic", "Review <b>x</b>"))   # raw text: the pages escape it
        self.assertEqual((it["finished"], it["finished_from"]), (int(dh._iso("2026-12-03T10:06:00Z")), "record"))   # the last record, not the file mtime
        self.assertEqual((it["tokens"], it["ctx_k"]), (37, 2.2))   # 7 + 30 once per request; the last request's input + cache
        for k in ("worktree_path", "worktree_exists"):
            self.assertNotIn(k, it)

    def test_a_large_transcript_gives_time_and_context_but_no_token_sum(self):
        pad = rec("2026-12-03T09:00:00.000Z", {"output_tokens": 9, "input_tokens": 1}, "r0") + "\n" + (json.dumps({"type": "user", "timestamp": "2026-12-03T09:00:01.000Z", "pad": "x" * 180}) + "\n") * 500
        tail = [rec("2026-12-03T11:00:00.000Z", {"output_tokens": 4, "input_tokens": 3000}, "r9")]
        self.agent("s1", "big444", raw=(pad + "\n".join(tail) + "\n").encode(), meta={"agentType": "t"})
        self.assertGreater(os.path.getsize(os.path.join(self.proj, D, "s1", "subagents", "agent-big444.jsonl")), fin.FIN_TAIL)
        out, err = self.run_it({("s1", D)})
        it = out["items"][0]
        self.assertEqual(err, "")   # the line the window cut is dropped, not reported as malformed
        self.assertEqual((it["finished"], it["ctx_k"]), (int(dh._iso("2026-12-03T11:00:00Z")), 3.0))
        self.assertNotIn("tokens", it)   # a partial sum would be wrong
        self.assertNotIn("task", it)     # no description in the meta: left out, not invented

    def test_a_transcript_with_no_records_falls_back_to_the_file_mtime(self):
        self.agent("s1", "ddd555", mtime=1700000000)
        it = self.run_it({("s1", D)})[0]["items"][0]
        self.assertEqual((it["finished"], it["finished_from"]), (1700000000, "mtime"))
        for k in ("type", "task", "tokens", "ctx_k"):
            self.assertNotIn(k, it)

    def test_the_worktree_cross_reference_says_exists_removed_or_nothing(self):
        gone = REPO + "/.claude/worktrees/agent-gone111"
        self.agent("s1", "live111", meta={"worktreePath": REPO + "/.claude/worktrees/agent-live111"})
        self.agent("s1", "gone111", meta={"worktreePath": gone})
        self.agent("s1", "elsew11", meta={"worktreePath": "/other/repo/.claude/worktrees/agent-elsew11"})   # repository not collected
        self.agent("s1", "nowt111", meta={"agentType": "research"})                                        # never had a worktree
        self.agent("s1", "prun111", meta={"worktreePath": REPO + "/.claude/worktrees/agent-prun111"})
        rows = [wt("main"), wt("agent-live111"), dict(wt("agent-prun111"), prunable=True)]
        got = {i["id"]: i for i in self.run_it({("s1", D)}, idx=fin.worktree_index([rows]))[0]["items"]}
        self.assertEqual((got["live111"]["worktree_path"], got["live111"]["worktree_exists"]), (REPO + "/.claude/worktrees/agent-live111", True))
        self.assertEqual((got["gone111"]["worktree_path"], got["gone111"]["worktree_exists"]), (gone, False))
        self.assertEqual((got["prun111"]["worktree_exists"]), False)   # git lists it, the directory is gone
        self.assertEqual(got["elsew11"]["worktree_path"], "/other/repo/.claude/worktrees/agent-elsew11")
        self.assertNotIn("worktree_exists", got["elsew11"])
        self.assertEqual([k for k in got["nowt111"] if k.startswith("worktree")], [])
        # with no rows collected (not a git repo, or the time budget skipped it) nothing is claimed
        got2 = {i["id"]: i for i in self.run_it({("s1", D)}, idx=fin.worktree_index([[]]))[0]["items"]}
        self.assertNotIn("worktree_exists", got2["gone111"])

    def test_earlier_sessions_list_their_finished_agents(self):
        self.agent("sid-g1", "old111", meta={"agentType": "rust-engineer", "description": "d"}, mtime=1700000100)
        self.agent("sid-g1", "old222", mtime=1700000200)
        self.agent("sid-g2", "old333", mtime=1700000300, d="-x-other")   # found through the events row's cwd, not the repo dir
        earlier = [{"repo": REPO, "worktrees": [
            {"path": REPO + "/.claude/worktrees/agent-old111", "tmux_session": "tm-gone", "session_id": "sid-g1", "last_event": 1700000150},
            {"path": REPO + "/.claude/worktrees/agent-old333", "tmux_session": "tm-gone", "session_id": "sid-g2", "last_event": 1700000400},
            {"path": REPO + "/.claude/worktrees/agent-nosid", "tmux_session": None, "session_id": None, "last_event": None}]}]
        ev = [{"tmux_session": "tm-gone", "session_id": "sid-g2", "cwd": "/x/other"}, {"tmux_session": "tm-x", "session_id": "sid-unrelated", "cwd": REPO}]
        idx = fin.worktree_index([[wt("main"), wt("agent-old111")]])
        err = io.StringIO()
        with redirect_stderr(err):
            out = fin.earlier_finished_agents(self.proj, ev, earlier, idx)
        # one entry per former tmux session: both Claude session ids merged, newest id first, every session id listed
        self.assertEqual([(o["session_id"], o["session_ids"], o["tmux_session"], o["total"]) for o in out], [("sid-g2", ["sid-g2", "sid-g1"], "tm-gone", 3)])
        self.assertEqual([i["id"] for i in out[0]["items"]], ["old333", "old222", "old111"])
        self.assertEqual(out[0]["items"][2]["worktree_exists"], True)
        self.assertEqual(err.getvalue(), "")
        # no worktree left on disk: an events row alone makes tm-gone a former session with its agents; with no rows and no worktrees nothing is listed
        self.assertEqual([(o["tmux_session"], o["total"]) for o in fin.earlier_finished_agents(self.proj, ev, [], idx)], [("tm-gone", 1)])
        self.assertEqual(fin.earlier_finished_agents(self.proj, [], [], idx), [])
        self.assertEqual(fin.earlier_finished_agents(self.proj, [], [None, {"repo": 5}, {"repo": REPO, "worktrees": [None, 3]}], idx), [])
        json.dumps(out)

    def test_the_snapshot_serves_the_fields_and_keeps_the_existing_ones(self):
        inbox = os.path.join(self.tmp, "inbox")
        os.makedirs(inbox)
        json.dump({"tm-live": {"state": "idle", "idle_min": 1}}, open(os.path.join(inbox, "dashboard-live.json"), "w"))
        ev = [{"tmux_session": "tm-live", "session_id": "sid-l1", "cwd": REPO, "ts": "2026-12-03T11:30:00Z"},
              {"tmux_session": "tm-gone", "session_id": "sid-g1", "cwd": REPO, "ts": "2026-12-03T10:00:00Z"}]
        open(os.path.join(inbox, "events.jsonl"), "w").write("\n".join(json.dumps(r) for r in ev) + "\n")
        self.agent("sid-l1", "fin1111", meta={"agentType": "qa"}, mtime=1700000000)
        self.agent("sid-g1", "old111", mtime=1700000000)
        rows = [wt("main"), wt("agent-old111"), wt("agent-fin1111")]
        snap = dh.build(inbox, self.proj, [], [], now=1792576800, worktrees={"tm-live": rows})
        s = snap["sessions"][0]
        self.assertEqual([i["id"] for i in s["finished_agents"]["items"]], ["fin1111"])
        self.assertEqual(s["finished_agents"]["items"][0]["worktree_exists"], True)
        self.assertEqual([o["session_id"] for o in snap["earlier_finished_agents"]], ["sid-g1"])
        self.assertIn("agents", s)
        self.assertIn("agent_worktrees", s)
        json.dumps(snap)


class TestFailureArms(Base):
    def test_unreadable_dir_gives_fewer_entries_and_one_line(self):
        self.agent("s1", "aaa111")
        with mock.patch.object(fin, "_scandir", mock.Mock(side_effect=PermissionError("x"))):
            out, err = self.run_it({("s1", D)})
            out2, err2 = self.run_it({("s1", D)})
        self.assertEqual((out, out2), ({"total": 0, "items": []},) * 2)
        self.assertEqual((err.count("\n"), "cannot be listed" in err, err2), (1, True, ""))   # not repeated by the 4 s cache

    def test_a_missing_subagents_dir_is_silent(self):
        out, err = self.run_it({("nope", D)})
        self.assertEqual((out["total"], err), (0, ""))

    def test_malformed_lines_are_skipped_with_one_line(self):
        good = rec("2026-12-03T10:00:00.000Z", {"output_tokens": 2, "input_tokens": 5}, "r1")
        self.agent("s1", "aaa111", ["not json", good, "[1, 2]", '{"timestamp": 5}', "{"], meta={"agentType": "t"})
        out, err = self.run_it({("s1", D)})
        it = out["items"][0]
        self.assertEqual((it["finished"], it["tokens"], it["type"]), (int(dh._iso("2026-12-03T10:00:00Z")), 2, "t"))
        self.assertEqual((err.count("\n"), "not JSON" in err), (1, True))

    def test_non_utf8_bytes_do_not_raise(self):
        good = rec("2026-12-03T10:00:00.000Z", {"output_tokens": 2, "input_tokens": 5}, "r1")
        raw = b'{"x": "\xff\xfe"}\n' + good.encode() + b"\n" + b"\xff\xff\n"
        self.agent("s1", "aaa111", raw=raw)
        self.agent("s1", "bbb222", raw=b"{}\n", meta=None)
        with open(os.path.join(self.proj, D, "s1", "subagents", "agent-bbb222.meta.json"), "wb") as f:
            f.write(b'{"agentType": "t\xff", "description": "d"}')
        out, err = self.run_it({("s1", D)})
        got = {i["id"]: i for i in out["items"]}
        self.assertEqual(got["aaa111"]["finished"], int(dh._iso("2026-12-03T10:00:00Z")))
        self.assertIn("type", got["bbb222"])
        json.dumps(out, ensure_ascii=False).encode("utf-8")

    def test_an_unreadable_transcript_falls_back_to_mtime_with_one_line(self):
        self.agent("s1", "aaa111", mtime=1700000000, meta={"agentType": "t"})
        real = open

        def deny(p, *a, **k):
            if str(p).endswith(".jsonl"):
                raise PermissionError(p)
            return real(p, *a, **k)
        with mock.patch.object(fin, "_open", deny):
            out, err = self.run_it({("s1", D)})
        it = out["items"][0]
        self.assertEqual((it["finished"], it["finished_from"], it["type"]), (1700000000, "mtime", "t"))
        self.assertEqual((err.count("\n"), "transcript cannot be read" in err), (1, True))
        self.assertEqual(fin._memo, {})   # a degraded result is not kept

    def test_a_bad_mtime_keeps_the_entry_without_a_time(self):
        self.agent("s1", "aaa111")
        real = os.scandir

        class Entry:
            def __init__(s, e, mt):
                s.name, s._e, s._mt = e.name, e, mt

            def stat(s):
                st = s._e.stat()
                return mock.Mock(st_size=st.st_size, st_mtime_ns=st.st_mtime_ns, st_mtime=s._mt)

        for bad in (float("nan"), float("inf"), -5.0, None):
            fin._LOGGED.clear()
            fin._memo.clear()

            def scan(p, bad=bad):
                cm = real(p)
                ents = [Entry(e, bad) for e in cm]
                cm.close()
                return mock.MagicMock(__enter__=lambda s: ents, __exit__=lambda *a: False)
            with mock.patch.object(fin, "_scandir", scan):
                out, err = self.run_it({("s1", D)})
            it = out["items"][0]
            self.assertNotIn("finished", it)
            self.assertEqual((err.count("\n"), "no usable modification time" in err), (1, True))
            json.dumps(out)

    def test_a_stat_failure_drops_that_entry_with_one_line(self):
        self.agent("s1", "aaa111")
        self.agent("s1", "bbb222")
        real = os.scandir

        class Entry:
            def __init__(s, e):
                s.name, s._e = e.name, e

            def stat(s):
                if "aaa111" in s.name:
                    raise OSError("gone")
                return s._e.stat()

        def scan(p):
            cm = real(p)
            ents = [Entry(e) for e in cm]
            cm.close()
            return mock.MagicMock(__enter__=lambda s: ents, __exit__=lambda *a: False)
        with mock.patch.object(fin, "_scandir", scan):
            out, err = self.run_it({("s1", D)})
        self.assertEqual(([i["id"] for i in out["items"]], err.count("cannot be examined")), (["bbb222"], 1))

    def test_a_malformed_meta_leaves_out_type_and_task(self):
        self.agent("s1", "aaa111", meta=None)
        open(os.path.join(self.proj, D, "s1", "subagents", "agent-aaa111.meta.json"), "w").write("{not json")
        self.agent("s1", "bbb222", meta=None)
        open(os.path.join(self.proj, D, "s1", "subagents", "agent-bbb222.meta.json"), "w").write("[1]")
        out, err = self.run_it({("s1", D)})
        for it in out["items"]:
            self.assertNotIn("type", it)
            self.assertNotIn("task", it)
        self.assertEqual((err.count("\n"), "not valid JSON" in err), (1, True))

    def test_a_non_utf8_session_id_is_skipped_with_one_line(self):
        self.agent("s1", "aaa111")
        out, err = self.run_it({("sid-\udcff", D), ("sid-\ud800", D), ("s1", D)})
        self.assertEqual(([i["id"] for i in out["items"]], err.count("non-UTF-8")), (["aaa111"], 1))
        json.dumps(out).encode("utf-8")

    def test_bad_event_rows_and_ids_are_ignored(self):
        bad = [None, "x", {"tmux_session": 1, "session_id": "s1", "cwd": REPO}, {"tmux_session": "tm-a", "session_id": "../s1", "cwd": REPO},
               {"tmux_session": "tm-a", "session_id": "s1", "cwd": 5}]
        self.assertEqual(dh.session_sid_dirs(bad, ["tm-a"]), {})
        self.assertEqual(fin.worktree_index([[None, {"path": 5}, {"path": ""}, {"path": "/b", "bare": True}]]), {"by_aid": {}, "roots": set()})


NODE = """
const txt = (v) => (v == null ? "" : String(v));
const esc = (v) => String(v == null ? "" : v).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
const bound = [];
const bindOpen = (d, key, def) => bound.push([key, def]);
const localTime = (iso) => "T:" + iso;
const shortDate = (iso) => "S:" + iso;
const kt = (n) => ((n || 0) / 1000).toFixed(1) + "k";
function el(tag, cls, text) { const n = {tag, cls: cls || "", text: text == null ? "" : String(text), kids: []}; n.append = (...k) => n.kids.push(...k); n.appendChild = (k) => n.kids.push(k); return n; }
const flat = (n) => [n.text].concat(n.kids.map(flat)).join("|");
%s
const out = {};
%s
console.log(JSON.stringify(out));
"""
ITEMS = {"total": 31, "items": [
    {"id": "a1<b>0000", "session_id": "s1", "era": "earlier", "type": "code-critic", "task": "Review <i>x</i>", "finished": 1796292000, "finished_from": "record", "tokens": 1234, "ctx_k": 55.5,
     "worktree_path": "/w/app/.claude/worktrees/agent-a1<b>0000", "worktree_exists": True},
    {"id": "b2000000", "session_id": "s1", "finished": 1796292100, "worktree_path": "/w/app/.claude/worktrees/agent-b2000000", "worktree_exists": False},
    {"id": "c3000000", "session_id": "s1"}]}
ORPHAN = {"reason": "running_at_restart", "text": "running at restart, not recovered", "state": "decommissioned", "stop_cause": "unexpected", "terminal_at": 1796292100}
EARLIER = [{"tmux_session": "tm-gone", "session_id": "sid-g1", "session_ids": ["sid-g1", "sid-g0"], "last_event": 1796292000, "orphan": ORPHAN, **ITEMS}, {"tmux_session": None, "session_id": "sid-x", "last_event": None, "total": 1, "items": [ITEMS["items"][2]]}]
WTS = [{"repo": "/w/app", "worktrees": [{"path": "/w/app/.claude/worktrees/agent-a1", "branch": "b", "short": "1", "detached": False, "tmux_session": "tm-gone", "session_id": "sid-g1", "last_event": None, "last_event_from": None}]}]


@unittest.skipUnless(shutil.which("node"), "node not installed")
class TestPages(unittest.TestCase):
    def node(self, fn, body):
        r = subprocess.run(["node", "-e", NODE % (fn, body)], capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout)

    def test_root_page_lists_finished_agents_collapsed_escaped_and_persisted(self):
        src = open(INDEX, encoding="utf-8").read()
        for needle in ("finishedAgentsEl(s)", "x.finished_agents", "d.earlier_finished_agents", "earlierWorktreesEl(wtEarlier, finEarlier)", '"sfa:" + s.id', '"sfa:earlier:" + (g.tmux || g.sids[0])'):
            self.assertIn(needle, src)
        a, b = src.index("const wtRef = "), src.index("function renderSession(")
        wtmap = "const wtMap = %s;\n" % json.dumps({"tm-a": {"cur": None, "agents": [], "fin": ITEMS}, "tm-n": {"cur": None, "agents": [], "fin": None}})
        got = self.node(wtmap + src[a:b], 'out.v = flat(finishedAgentsEl({name: "tm-a", id: "ida"})); out.bound = bound.splice(0); out.none = finishedAgentsEl({name: "tm-n", id: "idn"}); '
                        'out.missing = finishedAgentsEl({name: "tm-q", id: "idq"}); '
                        'out.e = flat(earlierWorktreesEl(%s, %s)); out.ebound = bound.splice(0); out.noFin = flat(earlierWorktreesEl(%s)); out.junkFin = !!earlierWorktreesEl(%s, [null, {session_id: 5}, {session_id: "z"}]);' % (json.dumps(WTS), json.dumps(EARLIER), json.dumps(WTS), json.dumps(WTS)))
        v = got["v"]
        self.assertIn("Finished agents (31) · newest 3 shown", v)
        self.assertIn("code-critic  ·  Review <i>x</i>", v)   # text node: never markup
        self.assertIn("a1<b>0000", v)
        self.assertIn("1.2k tokens", v)
        self.assertIn("context 55.5k", v)
        self.assertIn("worktree exists: /w/app/.claude/worktrees/agent-a1<b>0000", v)
        self.assertIn("worktree removed: /w/app/.claude/worktrees/agent-b2000000", v)
        self.assertRegex(v, r"finished \d{4}-\d{2}-\d{2} T:2026-12-03T10:00")   # local date, then localTime
        self.assertIn("agent c3000000", v)   # no type and no task: the id, nothing invented
        self.assertEqual(v.count("earlier session"), 1)   # only the entry of an earlier Claude session is tagged; current and unlabelled stay plain
        self.assertEqual(got["bound"], [["sfa:ida", False]])
        self.assertIsNone(got["none"])
        self.assertIsNone(got["missing"])
        self.assertIn("Finished agents (31)", got["e"])   # one block per former tmux session, merged by its name
        self.assertIn("tm-gone  ·  running at restart, not recovered  ·  stop cause unexpected  ·  ended T:", got["e"])
        self.assertIn("sessions sid-g1, sid-g0", got["e"])
        self.assertIn("tmux session unknown", got["e"])
        self.assertIn("session sid-x", got["e"])
        self.assertEqual(got["ebound"], [["swt:earlier", False], ["sfa:earlier:tm-gone", False], ["sfa:earlier:sid-x", False]])
        self.assertNotIn("Finished agents", got["noFin"])
        self.assertTrue(got["junkFin"])

    def test_live_page_lists_finished_agents_collapsed_escaped_and_remembers_open_lists(self):
        src = open(LIVE, encoding="utf-8").read()
        for needle in ("fin: s.finished_agents || null", "finView(h) + worktreesView(h)", "earlierGroups(snap)", "snap.earlier_finished_agents", 'addEventListener("toggle", trackFin, true)'):
            self.assertIn(needle, src)
        w0, w1 = src.index("function wtRow("), src.index("function harnessView(")
        a, b = src.index("function evWhen("), src.index("async function loadDiff(")
        got = self.node(src[w0:w1] + src[a:b], 'out.v = finView({name: "tm-a", fin: %s}); out.none = [finView({name: "tm-a"}), finView({name: "tm-a", fin: {items: []}})]; '
                        'finOpen.add("h:tm-a"); out.open = finView({name: "tm-a", fin: %s}); '
                        'out.side = sideWorktrees({earlier_agent_worktrees: %s, earlier_finished_agents: %s}); out.sideNone = sideWorktrees({earlier_agent_worktrees: %s});' % (
                            json.dumps(ITEMS), json.dumps(ITEMS), json.dumps(WTS), json.dumps(EARLIER), json.dumps(WTS)))
        v = got["v"]
        self.assertIn("Finished agents (31) &middot;".replace("&middot;", "·") + " newest 3 shown", v)
        self.assertIn("Review &lt;i&gt;x&lt;/i&gt;", v)
        self.assertNotIn("Review <i>", v)   # the raw markup never reaches the HTML string
        self.assertIn("agent-a1&lt;b&gt;0000", v)
        self.assertIn("worktree exists:", v)
        self.assertIn("worktree removed:", v)
        self.assertIn("1.2k tokens", v)
        self.assertIn("context 55.5k", v)
        self.assertIn("agent c3000000", v)
        self.assertEqual(v.count("earlier session"), 1)   # only the entry of an earlier Claude session is tagged
        self.assertIn("<details", v)
        self.assertNotIn(" open", v.split("<summary>")[0])   # collapsed by default
        self.assertEqual(got["none"], ["", ""])
        self.assertIn('data-fo="h:tm-a" open', got["open"])   # a list the viewer opened stays open on the next build
        self.assertIn("tm-gone · running at restart, not recovered · stop cause unexpected · ended S:", got["side"])
        self.assertIn("sessions sid-g1, sid-g0", got["side"])
        self.assertIn('data-fo="e:tm-gone"', got["side"])
        self.assertNotIn("Finished agents", got["sideNone"])


if __name__ == "__main__":
    unittest.main()
