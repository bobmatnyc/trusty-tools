"""Live view: former sessions and the current-or-earlier label (dashboard_former, GET /api/harness).

Covers: the orphan reason from the tm daemon's sessions.json (running at restart, ended earlier, unknown), the current Claude session id from the
events rows and the daemon record, the `era` label on agent worktrees of a shown session, one entry per former tmux session merging all its
Claude session ids and listed only while an agent worktree of it exists on disk, the sessions.json location and its bounded, cached read, each failure arm
(missing, unreadable, oversized, malformed, too deeply nested, wrong shape, odd timestamps) giving "unknown" and one deduplicated stderr line, and both pages' tags.
Synthetic data and a fixture sessions.json only; the real file is never read.
Test: tests/test_dashboard_former.py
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
import dashboard_former as fo  # noqa: E402
import dashboard_harness as dh  # noqa: E402

LIVE = os.path.join(ROOT, "templates", "dashboard", "live.html")
INDEX = os.path.join(ROOT, "templates", "dashboard", "index.html")
REPO = "/r/app"
E = lambda s: int(dh._iso(s))  # noqa: E731


def wt(name):
    return {"path": REPO if name == "main" else REPO + "/.claude/worktrees/" + name, "branch": "b", "short": "1234567", "head": "1" * 40,
            "detached": False, "bare": False, "current": name == "main"}


def drec(name, created, state="active", terminal=None, cause=None, sid=None):
    return {"id": "id-%s-%s" % (name, created), "tmux_name": name, "state": state, "created_at": created, "terminal_at": terminal, "stop_cause": cause, "claude_session_id": sid}


class Base(unittest.TestCase):
    def setUp(self):
        fo._LOGGED.clear()
        fo._memo.clear()
        self.tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.proj = os.path.join(self.tmp, "projects")
        os.makedirs(self.proj)

    def daemon(self, recs, name="sessions.json"):
        p = os.path.join(self.tmp, name)
        with open(p, "w") as f:
            json.dump({"sessions": {str(i): r for i, r in enumerate(recs)}}, f)
        return p

    def agent(self, sid, aid, mtime=1700000000, cwd=REPO):
        d = os.path.join(self.proj, dh.encode_cwd(cwd), sid, "subagents")
        os.makedirs(d, exist_ok=True)
        p = os.path.join(d, "agent-%s.jsonl" % aid)
        open(p, "w").write("{}\n")
        os.utime(p, (mtime, mtime))

    def quiet(self, fn, *a, **k):
        err = io.StringIO()
        with redirect_stderr(err):
            out = fn(*a, **k)
        return out, err.getvalue()


class TestFormer(Base):
    def test_orphan_reason_from_the_daemon_record(self):
        p = self.daemon([
            drec("tm-boom", "2026-12-02T11:35:04.5Z", "decommissioned", "2026-12-03T19:30:42.96Z", "unexpected"),
            drec("tm-act", "2026-12-02T11:35:04Z"),
            drec("tm-calm", "2026-12-02T11:35:04Z", "stopped", None, "deliberate"),
            drec("tm-late", "2026-12-03T20:00:00Z"),   # created after the last event: the events belong to nothing it describes
            drec("tm-reuse", "2026-12-01T09:00:00Z", "decommissioned", "2026-12-03T19:30:42Z", "unexpected"),
            drec("tm-reuse", "2026-12-03T19:33:00Z")])
        recs, err = self.quiet(fo.daemon_records, p)
        last = E("2026-12-03T18:21:21Z")
        got = {n: fo.orphan_of(recs, n, last) for n in ("tm-boom", "tm-act", "tm-calm", "tm-late", "tm-none", "tm-reuse")}
        self.assertEqual({n: g["reason"] for n, g in got.items()},
                         {"tm-boom": "running_at_restart", "tm-act": "running_at_restart", "tm-calm": "ended_earlier", "tm-late": "ended_earlier",
                          "tm-none": "unknown", "tm-reuse": "running_at_restart"})   # tm-reuse: the record the events fall under, not the newer one
        self.assertEqual((got["tm-boom"]["text"], got["tm-boom"]["stop_cause"], got["tm-boom"]["terminal_at"], got["tm-boom"]["state"]),
                         ("running at restart, not recovered", "unexpected", E("2026-12-03T19:30:42Z"), "decommissioned"))
        self.assertEqual((got["tm-calm"]["text"], got["tm-calm"]["stop_cause"], got["tm-calm"]["terminal_at"]), ("ended earlier", "deliberate", None))
        self.assertEqual(got["tm-none"], {"reason": "unknown", "text": "unknown", "state": None, "stop_cause": None, "terminal_at": None})
        self.assertEqual(fo.orphan_of(None, "tm-boom", last)["reason"], "unknown")   # no usable file
        self.assertEqual(err, "")
        json.dumps(got)

    def test_current_session_comes_from_events_then_the_daemon_record(self):
        rows = [{"tmux_session": "tm-a", "session_id": "a2", "ts": "2026-12-03T12:00:00Z"}, {"tmux_session": "tm-a", "session_id": "a1", "ts": "2026-12-03T10:00:00Z"},   # out of order in the file
                {"tmux_session": "tm-b", "session_id": "b1", "ts": "2026-12-03T10:00:00Z"}, None, {"tmux_session": "tm-a", "session_id": "../x", "ts": "2026-12-03T13:00:00Z"},
                {"tmux_session": 7, "session_id": "z"}]
        names = ["tm-a", "tm-b", "tm-c", "tm-d"]
        self.assertEqual(fo.current_sids(rows, names, None), {"tm-a": "a2", "tm-b": "b1", "tm-c": None, "tm-d": None})   # newest by time, not file order
        recs = {"tm-a": [fo._record(drec("tm-a", "2026-12-03T11:00:00Z"))[1]],                                           # created before the newest event
                "tm-b": [fo._record(drec("tm-b", "2026-12-03T19:33:00Z"))[1]],                                           # created after it: the events are from before
                "tm-c": [fo._record(drec("tm-c", "2026-12-03T19:33:00Z", sid="c-rec"))[1]],                              # no event, the record names its id
                "tm-d": [fo._record(drec("tm-d", "2026-12-03T19:33:00Z"))[1]]}
        self.assertEqual(fo.current_sids(rows, names, recs), {"tm-a": "a2", "tm-b": None, "tm-c": "c-rec", "tm-d": None})
        recs["tm-b"] = [fo._record(drec("tm-b", "2026-12-03T19:33:00Z", sid="b-rec"))[1]]
        self.assertEqual(fo.current_sids(rows, ["tm-b"], recs), {"tm-b": "b-rec"})
        self.assertEqual([fo.era(s, "a2") for s in ("a2", "a1", None)], ["current", "earlier", None])

    def test_the_path_follows_the_tm_root_resolution(self):
        self.assertEqual(fo.daemon_sessions_path({"TRUSTY_MPM_ROOT": "/x/root"}), "/x/root/session-manager/sessions.json")
        self.assertEqual(fo.daemon_sessions_path({"TRUSTY_MPM_CONFIG_DIR": "/c"}, "/srv/none"), "/c/.trusty-mpm/session-manager/sessions.json")
        path, err = self.quiet(fo.daemon_sessions_path, {"TRUSTY_MPM_CONFIG_DIR": "relative"})   # a broken install: no path, one line
        self.assertEqual((path, err.count("\n"), "install paths" in err), (None, 1, True))

    def test_daemon_records_are_read_bounded_and_cached(self):
        p = self.daemon([drec("tm-a", "2026-12-02T11:35:04Z")])
        opens = []
        real = open

        def counting(path, *a, **k):
            opens.append(path)
            return real(path, *a, **k)
        with mock.patch.object(fo, "_open", counting):
            first = fo.daemon_records(p)
            second = fo.daemon_records(p)
            self.assertEqual((len(opens), first is second), (1, True))   # kept by (size, mtime_ns): one read for two polls
            self.daemon([drec("tm-a", "2026-12-02T11:35:04Z"), drec("tm-b", "2026-12-02T11:35:04Z")])
            self.assertEqual(sorted(fo.daemon_records(p)), ["tm-a", "tm-b"])   # a changed file is read again
            self.assertEqual(len(opens), 2)
        fo._memo.clear()
        with mock.patch.object(fo, "DAEMON_MAX", 10), mock.patch.object(fo, "_open", counting):
            n = len(opens)
            self.assertIsNone(fo.daemon_records(p))
            self.assertEqual(len(opens), n)   # over the cap: never opened


class TestFormerSessions(Base):
    def test_a_former_session_merges_its_session_ids_and_is_listed_only_with_a_worktree(self):
        w = lambda aid, tmux, sid, last: {"path": REPO + "/.claude/worktrees/agent-" + aid, "branch": "b", "short": "1234567", "detached": False,  # noqa: E731
                                          "tmux_session": tmux, "session_id": sid, "last_event": last}
        earlier = [{"repo": REPO, "worktrees": [
            w("a0", "tm-bench", "bench-a", E("2026-11-26T11:32:44Z")), w("b0", "tm-bench", "bench-b", E("2026-11-26T12:56:48Z")),
            w("l0", "tm-live", "live-1", E("2026-12-03T12:00:00Z")), w("x0", "tm-architect", "arch-1", None), w("p0", dh.POLLER, "poll-1", None),
            w("u0", None, "sid-unk", None)]}]
        ev = [{"tmux_session": "tm-bench", "session_id": "bench-c", "cwd": REPO, "ts": "2026-11-26T10:00:00Z"},   # a Claude session of it that left no worktree
              {"tmux_session": "tm-nowt", "session_id": "nowt-1", "cwd": REPO, "ts": "2026-11-27T10:00:00Z"},   # a former session with no worktree at all
              {"tmux_session": "tm-bench", "session_id": "../x", "cwd": REPO, "ts": "2026-12-01T10:00:00Z"}]
        recs = fo.daemon_records(self.daemon([drec("tm-bench", "2026-11-24T20:00:00Z", "decommissioned", "2026-12-03T19:30:42Z", "unexpected")]))
        out, err = self.quiet(fo.former_sessions, ev, earlier, ["tm-live"], recs)
        self.assertEqual([o["tmux_session"] for o in out], ["tm-bench", None])   # shown, Architect and poller sessions and tm-nowt are not listed
        o, u = out
        self.assertEqual((o["session_id"], o["session_ids"], o["session_count"], o["last_event"]), ("bench-b", ["bench-b", "bench-a", "bench-c"], 3, E("2026-11-26T12:56:48Z")))
        self.assertEqual([x["path"].rsplit("-", 1)[1] for x in o["worktrees"]], ["b0", "a0"])   # newest first
        self.assertEqual((o["orphan"]["reason"], o["orphan"]["stop_cause"]), ("running_at_restart", "unexpected"))
        self.assertEqual((u["session_id"], u["last_event"], u["orphan"]["reason"], len(u["worktrees"])), ("sid-unk", None, "unknown", 1))   # no tmux name: keyed by its session id
        self.assertEqual(err, "")
        json.dumps(out)

    def test_bad_input_gives_no_entry_and_never_raises(self):
        junk = [None, {"worktrees": "x"}, {"worktrees": [None, {"path": "/p"}, {"path": "/q", "tmux_session": 5, "session_id": "../x"}]}]
        self.assertEqual(fo.former_sessions([None, {"tmux_session": 5}], junk, [], None), [])
        self.assertEqual(fo.former_sessions(None, None), [])

    def test_an_events_row_with_a_non_text_session_id_is_skipped(self):   # #12663: never raises
        earlier = [{"repo": REPO, "worktrees": [{"path": REPO + "/.claude/worktrees/agent-a0", "tmux_session": "tm-bench", "session_id": "bench-a", "last_event": None}]}]
        ev = [{"tmux_session": "tm-bench", "session_id": v, "cwd": REPO, "ts": "2026-11-26T10:00:00Z"} for v in (None, 7, ["bench-b"], {"s": 1})]
        out, _ = self.quiet(fo.former_sessions, ev, earlier, [], None)
        self.assertEqual([(o["tmux_session"], o["session_ids"]) for o in out], [("tm-bench", ["bench-a"])])


class TestEra(Base):
    def snap(self, daemon=None, extra=()):
        inbox = os.path.join(self.tmp, "inbox")
        os.makedirs(inbox, exist_ok=True)
        json.dump({"tm-live": {"state": "idle", "idle_min": 1}}, open(os.path.join(inbox, "dashboard-live.json"), "w"))
        ev = [{"tmux_session": "tm-live", "session_id": "sid-old", "cwd": REPO, "ts": "2026-12-03T10:00:00Z"},
              {"tmux_session": "tm-live", "session_id": "sid-new", "cwd": REPO, "ts": "2026-12-03T12:00:00Z"}]
        open(os.path.join(inbox, "events.jsonl"), "w").write("\n".join(json.dumps(r) for r in ev) + "\n")
        self.agent("sid-old", "old111", 1700000100)
        self.agent("sid-new", "new222", 1700000200)
        rows = [wt("main"), wt("agent-old111"), wt("agent-new222")] + list(extra)
        return dh.build(inbox, self.proj, [], [], now=1792576800, worktrees={"tm-live": rows}, daemon_sessions=daemon)

    def test_agent_worktrees_carry_their_session_and_era(self):
        s = self.snap()["sessions"][0]
        self.assertEqual(s["current_session_id"], "sid-new")
        self.assertEqual({w["path"].rsplit("/", 1)[1]: (w["session_id"], w["era"]) for w in s["agent_worktrees"]},
                         {"agent-old111": ("sid-old", "earlier"), "agent-new222": ("sid-new", "current")})
        json.dumps(s)

    def test_a_record_newer_than_the_events_makes_every_known_session_earlier(self):
        p = self.daemon([drec("tm-live", "2026-12-03T19:33:11Z")])   # recovered after the restart; its Claude has sent no event yet
        s = self.snap(p)["sessions"][0]
        self.assertIsNone(s["current_session_id"])
        self.assertEqual({w["era"] for w in s["agent_worktrees"]}, {"earlier"})

    def test_the_snapshot_lists_a_former_session_with_its_orphan_reason(self):
        self.agent("sid-gone", "g0", 1700000300)
        self.agent("sid-gone", "p0", 1700000400)
        inbox = os.path.join(self.tmp, "inbox")
        p = self.daemon([drec("tm-gone", "2026-12-02T11:35:04Z", "decommissioned", "2026-12-03T19:30:42Z", "unexpected")])
        extra = (wt("agent-g0"), dict(wt("agent-p0"), prunable=True))   # g0 is on disk, p0 is gone (git lists it as prunable)
        self.snap(p, extra)   # writes the inbox
        with open(os.path.join(inbox, "events.jsonl"), "a") as f:
            f.write(json.dumps({"tmux_session": "tm-gone", "session_id": "sid-gone", "cwd": REPO, "ts": "2026-12-03T18:21:21Z"}) + "\n")
        snap = dh.build(inbox, self.proj, [], [], now=1792576800, worktrees={"tm-live": [wt("main"), *extra]}, daemon_sessions=p)
        (o,) = snap["former_sessions"]
        self.assertEqual((o["tmux_session"], o["session_ids"], o["orphan"]["text"]), ("tm-gone", ["sid-gone"], "running at restart, not recovered"))
        self.assertEqual([w["path"].rsplit("/", 1)[1] for w in o["worktrees"]], ["agent-g0"])   # the prunable p0 is not on disk
        self.assertEqual(set(snap), {"generated", "epoch", "window_s", "architect", "sessions", "messages", "docs", "sources", "worktrees_partial", "earlier_agent_worktrees", "former_sessions", "worktree_meta"})


class TestFailureArms(Base):
    def arm(self, make):
        """daemon_records for the file `make` builds: (result, stderr of the first call, stderr of the second)."""
        p = make()
        out, err = self.quiet(fo.daemon_records, p)
        _, err2 = self.quiet(fo.daemon_records, p)
        return out, err, err2

    def assertArm(self, make, needle):
        out, err, err2 = self.arm(make)
        self.assertIsNone(out)
        self.assertEqual((err.count("\n"), needle in err, err2), (1, True, ""))   # one line, and not repeated by the 4 s cache
        self.assertEqual(fo.orphan_of(out, "tm-a", 1)["reason"], "unknown")

    def test_a_missing_file(self):
        self.assertArm(lambda: os.path.join(self.tmp, "nope.json"), "missing")

    def test_an_unreadable_file(self):
        p = self.daemon([drec("tm-a", "2026-12-02T11:35:04Z")])
        with mock.patch.object(fo, "_open", mock.Mock(side_effect=PermissionError("x"))):
            self.assertArm(lambda: p, "cannot be read")

    def test_an_oversized_file(self):
        p = self.daemon([drec("tm-a", "2026-12-02T11:35:04Z")])
        with mock.patch.object(fo, "DAEMON_MAX", 20):
            self.assertArm(lambda: p, "larger than 20 bytes")

    def test_malformed_json_and_non_utf8_bytes(self):
        for raw in (b"{not json", b'{"sessions": {"a": "\xff\xfe"}}'):
            fo._LOGGED.clear()
            fo._memo.clear()
            p = os.path.join(self.tmp, "bad.json")
            open(p, "wb").write(raw)
            self.assertArm(lambda: p, "not valid JSON")

    def test_deeply_nested_json_under_the_cap_says_unknown_and_never_raises(self):
        # json.loads raises RecursionError, not ValueError, for ~100k nested "["; 100000 bytes is under DAEMON_MAX
        p = os.path.join(self.tmp, "deep.json")
        open(p, "wb").write(b"[" * 100000)
        self.assertLess(100000, fo.DAEMON_MAX)
        self.assertArm(lambda: p, "not valid JSON")

    def test_the_wrong_shape(self):
        for doc in ([1, 2], {"sessions": [1]}, {"other": {}}, None):
            fo._LOGGED.clear()
            fo._memo.clear()
            p = os.path.join(self.tmp, "shape.json")
            json.dump(doc, open(p, "w"))
            self.assertArm(lambda: p, "no sessions object")

    def test_odd_timestamps_skip_the_record_and_say_unknown(self):
        p = self.daemon([drec("tm-a", "yesterday"), drec("tm-a", "2026-12-02T11:35:04Z", "decommissioned", "soon", "unexpected"), drec("tm-a", None), drec("tm-b", "2026-12-02T11:35:04Z"),
                         {"tmux_name": 5}, "junk"])
        recs, err = self.quiet(fo.daemon_records, p)
        self.assertEqual(sorted(recs), ["tm-b"])
        self.assertEqual((fo.orphan_of(recs, "tm-a", E("2026-12-03T00:00:00Z"))["reason"], err.count("\n"), "time that cannot be read" in err), ("unknown", 1, True))

    def test_build_never_raises_when_the_daemon_file_is_unusable(self):
        s = TestEra.snap(self, os.path.join(self.tmp, "nope.json"))
        self.assertEqual(s["sessions"][0]["current_session_id"], "sid-new")   # without records the newest event is the current session
        self.assertEqual(s["former_sessions"], [])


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
AW = [{"path": "/w/app/.claude/worktrees/agent-old<1>", "branch": "b1", "short": "1", "detached": False, "era": "earlier", "session_id": "s-old"},
      {"path": "/w/app/.claude/worktrees/agent-new2", "branch": "b2", "short": "2", "detached": False, "era": "current", "session_id": "s-new"},
      {"path": "/w/app/.claude/worktrees/agent-unk3", "branch": "b3", "short": "3", "detached": False, "era": None, "session_id": None}]


@unittest.skipUnless(shutil.which("node"), "node not installed")
class TestPages(unittest.TestCase):
    def node(self, fn, body):
        r = subprocess.run(["node", "-e", NODE % (fn, body)], capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout)

    def test_root_page_tags_only_the_earlier_worktrees(self):
        src = open(INDEX, encoding="utf-8").read()
        self.assertIn("eraTag(w)", src)
        a, b = src.index("const wtRef = "), src.index("function renderSession(")
        wtmap = "const wtMap = %s;\n" % json.dumps({"tm-a": {"cur": None, "agents": AW}})
        got = self.node(wtmap + src[a:b], 'out.v = flat(agentWorktreesEl({name: "tm-a", id: "ida"}));')
        rows = got["v"].split("|")
        self.assertEqual([r.endswith("earlier session") for r in rows if "/agent-" in r], [True, False, False])
        self.assertIn("agent-old<1>", got["v"])   # a text node: never markup

    def test_live_page_tags_only_the_earlier_worktrees_and_escapes(self):
        src = open(LIVE, encoding="utf-8").read()
        self.assertIn('w.era === "earlier" ? "earlier session"', src)
        w0, w1 = src.index("function wtRow("), src.index("function harnessView(")
        got = self.node(src[w0:w1], 'out.v = worktreesView({wt: [], awt: %s});' % json.dumps(AW))
        v = got["v"]
        self.assertEqual(v.count("earlier session"), 1)
        self.assertIn("agent-old&lt;1&gt;", v)
        self.assertNotIn("agent-old<1>", v)


if __name__ == "__main__":
    unittest.main()
