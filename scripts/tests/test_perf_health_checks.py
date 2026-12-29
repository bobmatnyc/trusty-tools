"""Tests for scripts/perf_health_checks.py (#14231). Fakes only: no daemon is called.

Each case drives ticks 15 minutes apart through the committed data file, with
every call pointed at a canned reply, and compares the exact list of alerts.
Run: python3 -m unittest discover -s scripts/tests -p 'test_perf_health_checks.py'
"""

import copy
import json
import os
import shutil
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import unittest.mock
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]
sys.dont_write_bytecode = True
sys.path.insert(0, str(SCRIPTS))

import perf_alert_deliver as deliver  # noqa: E402
import perf_health_checks as engine  # noqa: E402
import perf_proc_footprint as counters  # noqa: E402

rules, store = engine.rules, engine.store
DATA = json.loads((SCRIPTS / "perf_health_data.json").read_text())
START, TICK, GIB = 1_800_000_000, 900, 1 << 30
EXPECT = {c["id"]: c["expect"] for c in DATA["checks"] if c["type"] == "query"}


PIDS = {42: "search.footprint", 43: "memory.footprint"}
QUERY_IDS = {c["params"]["body"]["text"]: c["id"] for c in DATA["calls"]
             if c.get("method") == "search.query"}


class Daemons(socketserver.ThreadingUnixStreamServer):
    """Both fake daemons on one socket. `replies` maps a method, or the call id of a
    Search query, to a result; None hangs and bytes are sent as they are."""
    daemon_threads, block_on_close = True, False


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        request = json.loads(self.rfile.readline())
        method, params = request["method"], request["params"]
        self.server.seen.append(method)
        name = QUERY_IDS[params["body"]["text"]] if method == "search.query" else method
        result = self.server.replies[name]
        if result is None:
            self.server.quit.wait(8)
        elif isinstance(result, bytes):
            self.wfile.write(result)
        else:
            if method == "tools/call":
                result = tool_reply(result)
            self.wfile.write(json.dumps({"jsonrpc": "2.0", "id": 1, "result": result}).encode()
                             + b"\n")


def tool_reply(body):
    """The MCP envelope of every tools/call: crates/trusty-memory/src/transport/rpc.rs:426-442."""
    return {"content": [{"type": "text", "text": json.dumps(body)}]}


def query_reply(path, content):
    """A search.query result: crates/trusty-search/src/service/server/search.rs:1000-1006,
    `meta` from search_meta.rs:59-124 with `embedder` from embedder_view.rs:72-83, a row from
    core/indexer/types.rs:19-43. From source only: the one live query timed out."""
    meta = {"last_indexed": store.iso(START), "results_may_be_stale": False,
            "search_capabilities": ["bm25", "vector", "kg"], "stale_index_root": False,
            "dropped_total": 0, "bm25_lane_degraded": False, "bm25_truncated": False,
            "bm25_truncation_unavailable_reason": None, "vector_unavailable": False,
            "embedder_error": None, "vector_disabled_by_config": False,
            "exact_match_floor": True, "exact_match_literal": None,
            "exact_match_degraded": False, "exact_match_full_scan": False,
            "embedder": {"active": "python", "intended": "python", "bootstrap": "ready",
                         "note": None}}

    def row(path, content):
        return {"id": f"{path}:1:2", "file": f"/r/{path}", "path": path, "start_line": 1,
                "end_line": 2, "content": content, "score": 0.5, "match_reason": "hybrid"}
    return {"results": [row("other.rs", "#76750"), row(path, content)], "intent": "Definition",
            "latency_ms": 9, "meta": meta}


def status_reply():
    """A search.index.status result: crates/trusty-search/src/service/server/status.rs:448-545,
    seen live 2026-12-24."""
    stage = {"status": "ready", "paused": False}
    return {"index_id": "i", "root_path": "/r", "chunk_count": 1000, "corpus_open_failure": None,
            "migration_error": None, "status": "ready",
            "stages": {"lexical": dict(stage), "semantic": dict(stage), "graph": dict(stage)},
            "semantic_coverage": {"vectors_present": 1000, "vectors_unavailable_reason": None},
            "last_indexed": store.iso(START), "last_walk_error": None, "walk_refused": False,
            "watcher": {"active": False, "network_mount_degraded": False, "degraded_reason": None,
                        "roots": []},
            "degraded_reason": None, "vector_lane": "enabled", "vector_lane_block": None}


class World(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="ph"))
        self.addCleanup(shutil.rmtree, self.root, ignore_errors=True)
        self.state = self.root / "state"
        self.server = Daemons(str(self.root / "s"), Handler)
        self.server.seen, self.server.quit = [], threading.Event()
        self.addCleanup(self.server.quit.set)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        threading.Thread(target=self.server.serve_forever, args=(0.02,), daemon=True).start()
        self.now, self.load, self.count = START, [1.0, 1.0, 1.0], 0
        self.data = copy.deepcopy(DATA)
        self.replies = {
            "search.exact": query_reply(EXPECT["search.exact"], ""),
            "search.issue": query_reply("a.rs", "// #7675: x"),
            "search.semantic": query_reply(EXPECT["search.semantic"], ""),
            "search.index.status": status_reply(),
            # crates/trusty-memory/src/service/types.rs:336-353, seen live 2026-12-24
            "memory.status": {
                "version": "0.0.0", "palace_count": 3, "default_palace": None, "data_root": "/r",
                "total_drawers": 900, "total_vectors": 1900, "total_kg_triples": 5,
                "cached_palace_count": 1},
            # crates/trusty-memory/src/console_metrics/mod.rs:147-161, in the envelope; seen live 2026-12-24
            "tools/call": {
                "service_id": "trusty-memory", "status": "ok", "version": "0.0.0",
                "metrics_schema_version": 5, "collected_at_unix": START,
                "metrics": {"total_drawers": 1000, "total_vectors": 2000, "palace_count": 3,
                            "palaces": [{"id": "p", "drawer_count": 3}]}}}
        self.server.replies = self.replies
        self.files = {"git.source": START, "search.footprint": 20 * GIB, "memory.footprint": GIB}
        for call in self.data["calls"]:
            path = str(self.root / call["id"])
            if call["kind"] == "rpc":
                call["socket"] = str(self.root / "s")
            elif call["kind"] == "footprint":
                call["pid_argv"] = ["echo", '"PID" = %d;' % (42 if "search" in path else 43)]
            else:
                call["argv"] = ["cat", path]
        fake = unittest.mock.patch.object(counters, "system_reader", lambda: lambda pid: counters.Counters(
            0, 1, self.files[PIDS[pid]], 1))
        fake.start()
        self.addCleanup(fake.stop)
        self.assertEqual(self.main("init"), 0)

    def main(self, command, *more):
        """A command other than tick, with its output dropped."""
        out, sys.stdout = sys.stdout, open(os.devnull, "w")
        try:
            return engine.main([command, "--state-dir", str(self.state), *more])
        finally:
            sys.stdout.close()
            sys.stdout = out

    def set_at(self, call, path, value):
        """Set the field at a dotted path in one canned reply."""
        *parents, last = path.split(".")
        obj = self.replies[call]
        for part in parents:
            obj = obj[part]
        old, obj[last] = obj[last], value
        return old

    def call(self, name):
        return next(c for c in self.data["calls"] if c["id"] == name)

    def check(self, name):
        return next(c for c in self.data["checks"] if c["id"] == name)

    def write(self):
        for name, reply in self.files.items():
            (self.root / name).write_text(str(reply))
        (self.root / "data.json").write_text(json.dumps(self.data))

    def tick(self, times=1, step=TICK, seconds=120):
        """Run ticks; the exit code of the last. New alerts are read by `due`."""
        for _ in range(times):
            self.write()
            code, self.line = engine.tick(self.root / "data.json", self.state, seconds,
                                          now=self.now, load_fn=lambda: self.load)
            self.now += step
        return code

    def due(self):
        """The alerts written since the last call, as (check, change)."""
        path = self.state / store.ALERTS
        rows = [json.loads(x) for x in path.read_text().splitlines()] if path.exists() else []
        fresh, self.count = rows[self.count:], len(rows)
        for row in fresh:
            self.assertEqual(sorted(row), ["change", "check", "id", "text", "ts"])
            self.assertNotIn("\n", row["text"])
            named = [p for p in ("memory", "search") if p in json.dumps(row).lower()]
            self.assertLess(len(named), 2, f"one alert names both products: {row}")
        return [(r["check"], r["change"]) for r in fresh]

    def entry(self, name):
        return json.loads((self.state / store.STATE).read_text())["checks"][name]

    def assert_one_alert(self, check, code, good):
        """Bad on the second failure only, silent while bad, one alert on recovery."""
        self.assertEqual((self.tick(), self.due()), (10, []), self.line)
        self.assertEqual((self.tick(), self.due()), (11, [(check, "bad")]), self.line)
        self.assertEqual(self.entry(check)["code"], code)
        self.assertEqual((self.tick(3), self.due()), (11, []), self.line)
        good()
        self.assertEqual((self.tick(), self.due()), (0, [(check, "recovered")]), self.line)
        self.assertEqual((self.tick(2), self.due()), (0, []), self.line)


class Checks(World):
    """One cause gives one alert, and one more on recovery."""

    def case(self, replies, name, value, check, code):
        self.assertEqual((self.tick(4), self.due()), (0, []))
        good = replies[name]
        replies[name] = value
        self.assert_one_alert(check, code, lambda: replies.update({name: good}))

    def test_wrong_answer(self):
        for name in EXPECT:
            with self.subTest(name):
                self.setUp()
                self.case(self.replies, name, query_reply("no.rs", "#76751"), name, "wrong-answer")

    def test_right_file_below_the_top_three(self):
        reply = self.replies["search.exact"]
        reply = dict(reply, results=[reply["results"][0]] * 3 + reply["results"])
        self.case(self.replies, "search.exact", reply, "search.exact", "wrong-answer")

    def test_empty(self):
        reply = dict(self.replies["search.issue"], results=[])
        self.case(self.replies, "search.issue", reply, "search.issue", "empty")

    # check -> the reply field, and a bad value as the crates write it
    FLAGS = {
        "search.flag.bm25-lane": ("meta.bm25_lane_degraded", True),
        "search.flag.vector-lane": ("meta.vector_unavailable", True),
        "search.flag.embedder-error": ("meta.embedder_error", "embed timed out"),
        "search.flag.exact-lane": ("meta.exact_match_degraded", True),
        "search.flag.index-root": ("meta.stale_index_root", True),
        # crates/trusty-search/src/service/embedder_supervisor/embedder_view.rs:115
        "search.flag.fallback-embedder": (
            "meta.embedder.note", "Degraded: search results come from the ort fallback embedder"),
        "search.flag.lexical-stage": ("stages.lexical.status", "failed"),
        "search.flag.semantic-stage": ("stages.semantic.status", "failed"),
        "search.flag.graph-stage": ("stages.graph.status", "failed"),
        "search.flag.corpus-open": ("corpus_open_failure", {"kind": "timeout"}),
        "search.flag.migration": ("migration_error", [{"stage": "x"}]),
        "search.flag.walk-refused": ("walk_refused", True),
        "search.flag.vector-gate": ("vector_lane_block", {"reason": "embedder_mismatch"}),
        "search.flag.vector-count": ("semantic_coverage.vectors_unavailable_reason", "unreadable"),
        "search.flag.held": ("status", "held"),
        "search.flag.network-mount": ("watcher.network_mount_degraded", True)}

    def test_each_degraded_flag_has_its_own_state(self):
        """Each one goes bad while all the ones before it stay bad, and is heard."""
        self.assertEqual(set(self.FLAGS), {c["id"] for c in DATA["checks"] if c["type"] == "flag"})
        self.tick()
        old = {}
        for check, (path, value) in self.FLAGS.items():
            call = "search.exact" if path.startswith("meta") else "search.index.status"
            old[check] = (call, path, self.set_at(call, path, value))
            self.assertEqual((self.tick(2), self.due()), (11, [(check, "bad")]))
        for check, back in old.items():
            self.set_at(*back)
            self.tick()
            self.assertEqual(self.due(), [(check, "recovered")])
        self.assertEqual(self.tick(), 0, self.line)

    def test_a_flag_in_any_query_counts(self):
        self.tick()
        self.set_at("search.semantic", "meta.vector_unavailable", True)
        self.tick(2)
        self.assertEqual(self.due(), [("search.flag.vector-lane", "bad")])

    def test_a_flag_missing_from_the_reply_is_not_a_pass(self):
        self.tick()
        del self.replies["search.exact"]["meta"]["vector_unavailable"]
        del self.replies["search.exact"]["meta"]["embedder"]  # absent while the daemon starts
        self.tick(2)
        self.assertEqual(self.due(), [("search.flag.vector-lane", "bad")])
        self.assertEqual(self.entry("search.flag.vector-lane")["code"], "malformed")

    def test_a_pull_alone_never_alerts(self):
        # search.rs:964-970: true from a pull until the next reindex or reconcile
        self.tick()
        for name in EXPECT:
            self.set_at(name, "meta.results_may_be_stale", True)
        self.files["git.source"] = self.now
        self.assertEqual((self.tick(20), self.due()), (0, []), self.line)

    def test_malformed_replies(self):
        for name, value in (("search.exact", b"{\n"), ("search.exact", {"results": 3}),
                            ("search.index.status", {"chunk_count": "9"}), ("search.issue", [])):
            with self.subTest(name=name, value=value):
                self.setUp()
                self.case(self.replies, name, value, "search.reply", "malformed")

    def test_malformed_memory_reply(self):
        self.case(self.replies, "tools/call", {"metrics": {}}, "memory.reply", "malformed")
        self.setUp()
        self.case(self.replies, "memory.status", b"nope\n", "memory.reply", "malformed")

    def test_a_metrics_reply_without_the_tool_envelope(self):
        for result in ({"metrics": {"total_drawers": 1, "total_vectors": 1}}, {"content": []},
                       {"content": [{"type": "text", "text": "{"}]}, {"content": [3]}):
            with self.subTest(result):
                self.setUp()
                self.case(self.replies, "tools/call",
                          json.dumps({"id": 1, "result": result}).encode() + b"\n",
                          "memory.reply", "malformed")

    def test_a_search_error_reply(self):
        # crates/trusty-search/src/service/rpc/error.rs:77; this reply was seen live 2026-12-24
        error = {"code": -32005, "message": "query_timeout: /private/path"}
        self.case(self.replies, "search.exact", json.dumps(
            {"jsonrpc": "2.0", "id": 1, "error": error}).encode() + b"\n",
            "search.reply", "call-failed")
        self.assertNotIn("private", (self.state / store.ALERTS).read_text())
        self.assertIn("-32005", (self.state / store.ALERTS).read_text())

    def test_a_stopped_search_daemon_is_down_and_nothing_starts_it(self):
        """The calls as committed, a dead socket, and a trusty-search that records a start."""
        self.tick()
        home, started = self.root / "home", self.root / "started"
        (home / "trusty-search").mkdir(parents=True)
        with socket.socket(socket.AF_UNIX) as dead:  # the file a stopped daemon leaves
            dead.bind(str(home / "trusty-search" / "trusty-search.sock"))
        for name in ("trusty-search", "launchctl"):
            (self.root / name).write_text(f"#!/bin/sh\necho $0 $* >>{started}\nexit 1\n")
            (self.root / name).chmod(0o755)
        env = {"TRUSTY_DATA_DIR_OVERRIDE": str(home), "PATH": f"{self.root}:{os.environ['PATH']}"}
        for call in DATA["calls"]:
            if call["group"].startswith("search"):
                self.call(call["id"]).clear()
                self.data["calls"][DATA["calls"].index(call)].update(call)
        with unittest.mock.patch.dict(os.environ, env):
            self.tick(2)
        self.assertFalse(started.exists(), started.exists() and started.read_text())
        self.assertEqual(self.due(), [("search.reply", "bad")])
        self.assertEqual(self.entry("search.reply")["code"], "unreachable")

    def test_only_listed_read_only_calls_are_accepted(self):
        query = {"index_id": "i", "body": {"text": "t", "top_k": 5}}
        for change in ({"method": "search.index.reindex", "params": {"index_id": "i"}},
                       {"method": "search.index.status", "params": {}},
                       {"method": "search.query", "params": dict(query, more=1)},
                       {"method": "search.query", "params": {"index_id": "i", "body": {
                           "text": "t", "top_k": 5, "full": True}}},
                       {"kind": "cli", "argv": ["trusty-search"]},
                       {"kind": "text_int", "argv": ["/x/trusty-search", "status"]}):
            data = copy.deepcopy(self.data)
            data["calls"][0].update(change)
            with self.subTest(change), self.assertRaises(rules.DataError):
                rules.validate(data)

    def test_a_chunk_count_drop(self):
        self.case(self.replies, "search.index.status", dict(self.replies["search.index.status"],
                                                      chunk_count=890), "search.chunks", "count-drop")

    def test_a_memory_count_drop_is_a_warning_and_never_an_alert(self):
        for field, check, low in (("total_drawers", "memory.drawers", 970),
                                  ("total_vectors", "memory.vectors", 0)):
            with self.subTest(field):
                self.setUp()
                self.tick()
                self.replies["tools/call"]["metrics"][field] = low
                self.assertEqual((self.tick(5), self.due()), (10, []))
                self.assertEqual(self.entry(check)["code"], "count-drop")

    def test_the_daily_change_of_a_count_is_kept(self):
        for count in (1000, 990, 1089):
            self.replies["tools/call"]["metrics"]["total_drawers"] = count
            self.set_at("search.exact", "meta.last_indexed", store.iso(self.now))
            self.tick(4, step=6 * 3600)
        days = json.loads((self.state / store.STATE).read_text())["daily"]["memory.drawers"]
        self.assertEqual(len(days), 4)  # START is not midnight
        self.assertEqual([d["change_pct"] for d in days], [None, -1.0, 10.0, 0.0])
        self.assertEqual(max(d["max_fall_pct"] for d in days), 1.0)

    def test_a_count_within_the_limit_is_silent(self):
        self.tick()
        self.replies["search.index.status"]["chunk_count"] = 901
        self.replies["tools/call"]["metrics"].update(total_drawers=981, total_vectors=1961)
        self.assertEqual((self.tick(3), self.due()), (0, []))

    def test_a_count_drop_across_a_two_day_gap_is_seen(self):
        self.tick()
        self.now += 2 * 86400
        self.replies["search.index.status"].update(chunk_count=500)
        self.tick(2)
        self.assertEqual(self.due(), [("search.chunks", "bad")])

    def test_a_lasting_chunk_loss_is_never_called_recovered(self):
        self.tick(2)
        self.replies["search.index.status"]["chunk_count"] = 500
        self.tick(2)
        self.assertEqual(self.due(), [("search.chunks", "bad")])
        self.assertEqual((self.tick(20, step=6 * 3600), self.due()), (11, []), self.line)
        good = self.replies["search.index.status"]
        self.replies["search.index.status"] = b"no\n"  # two days without a count
        self.tick(8, step=6 * 3600)
        self.assertEqual(self.due(), [("search.reply", "bad")])
        self.replies["search.index.status"] = good
        self.tick(4, step=6 * 3600)
        self.assertEqual(self.due(), [("search.reply", "recovered")])
        good["chunk_count"] = 950
        self.assertEqual((self.tick(), self.due()), (0, [("search.chunks", "recovered")]))
        good["chunk_count"] = 900
        self.assertEqual((self.tick(8, step=6 * 3600), self.due()), (0, []), "a new reference")

    def test_freshness(self):
        self.tick()
        self.now += 2 * 86400
        self.assertEqual((self.tick(2), self.due()), (0, []), "no source commit since")
        self.files["git.source"] = START + 60
        self.assert_one_alert("search.freshness", "stale", lambda: self.set_at(
            "search.exact", "meta.last_indexed", store.iso(self.now)))
        self.now += 2 * 86400
        self.files["git.source"] = "not a number"
        self.tick(2)
        self.assertEqual(self.due(), [("search.freshness", "bad")])
        self.assertEqual(self.entry("search.freshness")["code"], "source-unreadable")

    def test_an_index_kept_current_by_the_file_watcher_is_fresh(self):
        """A watcher write moves meta.last_indexed, the corpus file's mtime (server/status.rs:136),
        and not the last_indexed of index.status, the last reindex (server/status.rs:299-300)."""
        self.tick()
        self.now += 2 * 86400
        self.files["git.source"] = self.now - 7200
        self.set_at("search.exact", "meta.last_indexed", store.iso(self.now - 3600))
        self.assertEqual((self.tick(4), self.due()), (0, []), self.line)

    def test_the_source_time_is_that_of_the_indexed_checkout(self):
        """origin/main moves with every fetch; the indexed files move with the main checkout."""
        def git(*args, cwd=self.root / "main", day=1):
            when = f"2026-01-0{day}T00:00:00Z"
            subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c",
                            "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", *args],
                           cwd=cwd, check=True, capture_output=True,
                           env=dict(os.environ, GIT_COMMITTER_DATE=when, GIT_AUTHOR_DATE=when))
        source = self.root / "main" / "crates" / "a" / "src" / "deep" / "x.rs"
        source.parent.mkdir(parents=True)
        git("init", "-q")
        for day, path in ((1, source), (2, self.root / "main" / "README.md")):
            path.write_text(str(day))
            git("add", "."), git("commit", "-q", "-m", "x", day=day)
        git("worktree", "add", "-q", "--detach", str(self.root / "wt"))
        (self.root / "wt" / "crates/a/src/deep/x.rs").write_text("3")
        git("commit", "-q", "-am", "x", cwd=self.root / "wt", day=3)
        git("update-ref", "refs/remotes/origin/main", "HEAD", cwd=self.root / "wt")
        call = next(c for c in DATA["calls"] if c["id"] == "git.source")
        with unittest.mock.patch.object(engine.calls_mod, "REPO", self.root / "wt"):
            got = engine.calls_mod.KINDS["text_int"](call, 30)["value"]
        self.assertEqual(store.iso(got), "2026-01-01T00:00:00Z")

    def test_footprint_limits(self):
        for name, high, warn in (("search", 29, 25), ("memory", 4, 2.5)):
            with self.subTest(name):
                self.setUp()
                self.files[f"{name}.footprint"] = int(warn * GIB)
                self.assertEqual((self.tick(3), self.due()), (10, []), "warn is recorded only")
                self.files[f"{name}.footprint"] = high * GIB
                self.tick(2)
                self.assertEqual(self.due(), [(f"{name}.footprint", "bad")])
                self.files[f"{name}.footprint"] = int(warn * GIB)
                self.assertEqual((self.tick(), self.due()), (11, []), "warn does not clear bad")
                self.files[f"{name}.footprint"] = GIB
                self.assertEqual((self.tick(), self.due()),
                                 (0, [(f"{name}.footprint", "recovered")]))

    def test_footprint_without_a_process(self):
        self.case(self.call("memory.footprint"), "pid_argv", ["echo", "{}"],
                  "memory.footprint", "unreachable")

    def test_a_footprint_that_cannot_be_read_is_a_failure(self):
        self.case(self.files, "memory.footprint", 0, "memory.footprint", "malformed")
        self.setUp()
        self.case(self.call("memory.footprint"), "pid_argv", ["echo", '"PID" = 99;'],
                  "memory.footprint", "call-failed")

    def test_a_footprint_is_read_without_the_tool_that_pauses(self):
        with unittest.mock.patch.object(engine.calls_mod, "run_program", return_value='"PID" = 43;') as run:
            got = engine.calls_mod.KINDS["footprint"]({"label": "x"}, 30)
        self.assertEqual((got, [c.args[0][0] for c in run.call_args_list]), ({"bytes": GIB}, ["launchctl"]))

    def test_no_recall_is_sent_or_accepted(self):
        self.tick()
        self.assertEqual(set(self.server.seen), {
            "memory.status", "tools/call", "search.query", "search.index.status"})
        self.call("memory.metrics")["params"] = {"name": "memory_recall", "arguments": {}}
        with self.assertRaises(engine.RunError):
            self.tick()


class HungCalls(World):
    """A hung call fails with a reason and holds up nothing else."""

    def setUp(self):
        super().setUp()
        self.data["limits"]["call_timeout_s"] = 0.4

    def test_a_hung_search_leaves_the_other_checks_running(self):
        self.tick()
        self.replies.update({name: None for name in EXPECT})
        # `sh` starts a grandchild that holds the pipe
        self.call("git.source")["argv"] = ["sh", "-c", "sleep 30; true"]
        begun = time.monotonic()
        self.tick(2)
        self.assertLess(time.monotonic() - begun, 15)
        self.assertEqual(self.due(), [("search.reply", "bad")])
        self.assertEqual(self.entry("search.exact")["result"], "blocked")
        for name in ("memory.reply", "memory.drawers", "search.footprint"):
            self.assertEqual((self.entry(name)["result"], self.entry(name)["last_run"]),
                             ("ok", self.now - TICK))

    def test_a_hung_memory_daemon(self):
        self.tick()
        self.replies["memory.status"] = None
        self.tick(2)
        self.assertEqual(self.due(), [("memory.reply", "bad")])
        self.assertEqual(self.entry("search.exact")["result"], "ok")

    def test_the_command_ends_within_its_bound(self):
        self.data["limits"]["call_timeout_s"] = 30
        self.replies.update({name: None for name in EXPECT})
        for call in self.data["calls"]:
            if "argv" in call:
                call["argv"] = ["sleep", "31.14231"]
        self.write()
        begun = time.monotonic()
        run = subprocess.run([sys.executable, "-I", str(SCRIPTS / "perf_health_checks.py"), "tick",
                              "--data", str(self.root / "data.json"), "--state-dir",
                              str(self.state), "--max-seconds", "5"], capture_output=True, text=True)
        self.assertLess(time.monotonic() - begun, 6)
        self.assertEqual(run.returncode, 10, run.stdout + run.stderr)
        self.assertRegex(run.stdout.splitlines()[-1], r"^perf-health warn: .*search.reply timeout")
        rows = subprocess.run(["ps", "-axo", "command"], capture_output=True, text=True).stdout
        self.assertEqual(sum(r.startswith("sleep 31.14231") for r in rows.splitlines()), 0)


class AlertRule(World):
    def wrong(self, on=True):
        self.replies["search.exact"] = query_reply("no.rs" if on else EXPECT["search.exact"], "")

    def test_one_failure_is_recorded_and_not_alerted(self):
        self.tick()
        for _ in range(3):
            self.wrong()
            self.assertEqual(self.tick(), 10)
            self.wrong(False)
            self.assertEqual(self.tick(), 0)
        self.assertEqual(self.due(), [])

    def test_a_bad_state_of_many_days_gives_one_alert(self):
        self.tick()
        self.wrong()
        self.tick(2)
        self.assertEqual(self.due(), [("search.exact", "bad")])
        self.tick(20)
        self.assertEqual((self.tick(20, step=6 * 3600), self.due()), (11, []))
        self.wrong(False)
        self.assertEqual((self.tick(), self.due()), (0, [("search.exact", "recovered")]))

    def test_known_failure_alerts_only_when_it_changes(self):
        self.check("search.exact")["known_failure"] = {"code": "wrong-answer", "reason": "x"}
        self.wrong()
        self.assertEqual((self.tick(4, step=40000), self.due()), (0, []))
        self.assertTrue(self.entry("search.exact")["known_failure"])
        self.replies["search.exact"]["results"] = []
        self.assertEqual((self.tick(), self.due()), (10, []))
        self.assertEqual((self.tick(), self.due()), (11, [("search.exact", "bad")]))
        self.wrong()
        self.assertEqual((self.tick(2), self.due()), (0, []), "known again is not recovered")
        self.wrong(False)
        self.assertEqual((self.tick(2), self.due()), (0, [("search.exact", "recovered")]))

    def test_the_summary_has_one_field_for_each_product(self):
        self.tick()
        self.wrong()
        self.files["memory.footprint"] = 4 * GIB
        self.assertEqual(self.tick(2), 11)
        self.assertIn(", memory: 1 bad (memory.footprint over-limit) 0 warn, "
                      "search: 1 bad (search.exact wrong-answer) 0 warn, engine: 0 bad 0 warn, ", self.line)
        self.assertEqual(self.due(), [("search.exact", "bad"), ("memory.footprint", "bad")])

    def test_a_check_belongs_to_one_product(self):
        self.data["checks"][1]["id"] = "both.exact"
        with self.assertRaises(rules.DataError):
            rules.validate(self.data)

    def test_an_alert_says_what_was_measured_and_the_limit(self):
        self.tick()
        self.wrong()
        self.load = [40.0, 30.0, 26.0]
        self.tick(2)
        row = json.loads((self.state / store.ALERTS).read_text())
        self.assertEqual(row, {
            "id": f"search.exact|bad|{START + 2 * TICK}", "ts": store.iso(START + 2 * TICK),
            "check": "search.exact", "change": "bad",
            "text": f"search.exact is bad since {store.iso(START + TICK)}: bm25_index.rs"
                    " not in the 2 results, limit rank 3 (load L15 26.0)"})
        self.assertTrue(all(e["load"] == self.load for e in json.loads(
            (self.state / store.STATE).read_text())["checks"].values()))


class Latency(World):
    def slow(self, ticks):
        """Grade ticks whose three queries each took 6 s."""
        real = engine.calls_mod.run_calls

        def run(*args):
            out = real(*args)
            for name in EXPECT:
                out[name]["seconds"] = 6.0
            return out
        engine.calls_mod.run_calls = run
        self.addCleanup(setattr, engine.calls_mod, "run_calls", real)
        self.tick(ticks)

    def test_slow_answers_alert_at_low_load(self):
        self.slow(4)
        self.assertEqual(self.due(), [])
        self.slow(1)
        self.assertEqual(self.due(), [("search.latency", "bad")])

    def test_slow_answers_are_only_recorded_at_high_load(self):
        self.load = [1.0, 1.0, 24.0]
        self.slow(8)
        self.assertEqual(self.due(), [])
        self.assertEqual(self.entry("search.latency")["result"], "ungraded")
        self.assertIn("6.00 s at L15 24.0", self.entry("search.latency")["detail"])


class StateFile(World):
    def break_state(self, text):
        self.tick()
        (self.state / store.STATE).write_text(text)
        self.assertEqual((self.tick(), self.due()), (11, [("engine.state", "bad")]))
        self.assertEqual((self.state / "state.corrupt.json").read_text(), text)
        self.assertEqual((self.tick(), self.due()), (0, [("engine.state", "recovered")]))
        self.assertEqual((self.tick(2), self.due()), (0, []))

    def test_corrupt_state_is_an_alert(self):
        for text in ("", '{"version": 1, "che', "[]", '{"version": 2}',
                     '{"version": 1, "last_run": null, "pause_since": null, "series": {},'
                     ' "outbox": [], "checks": {"search.exact": {"state": "ok"}}}'):
            with self.subTest(text):
                self.setUp()
                self.break_state(text)

    def test_missing_state_is_an_alert_unless_marked_as_the_first_run(self):
        self.assertEqual((self.tick(), self.due()), (0, []))
        self.assertFalse((self.state / store.MARKER).exists(), "the marker serves one run")
        (self.state / store.STATE).unlink()
        self.assertEqual((self.tick(), self.due()), (11, [("engine.state", "bad")]))

    def test_init_refuses_an_existing_state(self):
        self.tick()
        self.assertEqual(self.main("init"), engine.RUN_FAILED)

    def test_a_killed_write_leaves_the_old_state(self):
        self.tick()
        before = (self.state / store.STATE).read_bytes()
        real, store.os.replace = os.replace, None
        try:
            with self.assertRaises(TypeError):
                self.tick()
        finally:
            store.os.replace = real
        self.assertEqual((self.state / store.STATE).read_bytes(), before)
        self.assertEqual((self.tick(), self.due()), (0, []))

    def test_an_alert_cut_by_a_kill_is_written_once(self):
        self.tick()
        self.replies["search.exact"]["results"] = []
        self.tick(2)
        path = self.state / store.ALERTS
        whole = path.read_text()
        path.write_text(whole[:25])  # killed in the middle of the append
        self.tick()
        lines = path.read_text().splitlines()
        self.assertEqual(lines[1:], whole.splitlines())
        self.tick(2)
        self.assertEqual(path.read_text().splitlines(), lines)

    def test_a_second_run_at_the_same_time_is_refused(self):
        self.tick()
        with open(self.state / "lock", "w") as held:
            engine.fcntl.flock(held, engine.fcntl.LOCK_EX)
            with self.assertRaises(engine.RunError):
                self.tick()

    def test_a_bad_data_file_fails_the_run(self):
        self.write()
        for change in (lambda d: d["checks"][1].pop("expect"), lambda d: d.update(checks=[]),
                       lambda d: d["limits"].pop("fail_after"),
                       lambda d: d["checks"][1].update(blocked_by="memory.reply"),
                       lambda d: d["checks"][0].update(known_failure={"code": "a", "reason": "b"})):
            data = copy.deepcopy(self.data)
            change(data)
            with self.assertRaises(rules.DataError):
                rules.validate(data)
        (self.root / "data.json").write_text("{")
        run = subprocess.run([sys.executable, "-I", str(SCRIPTS / "perf_health_checks.py"), "tick",
                              "--data", str(self.root / "data.json"), "--state-dir",
                              str(self.state)], capture_output=True, text=True)
        self.assertEqual((run.returncode, run.stdout),
                         (20, "perf-health failed: data file is not JSON\n"))


class Pause(World):
    def pause(self, text=None, **times):
        body = dict({"since": self.now, "until": self.now + 3600, "reason": "bench"}, **times)
        (self.state / store.PAUSE).write_text(json.dumps(body) if text is None else text)

    def test_a_pause_is_recorded_and_ends_by_itself(self):
        self.tick()
        self.replies["search.exact"]["results"] = []
        self.server.seen.clear()
        self.pause()
        self.assertEqual((self.tick(4), self.due()), (10, []))
        self.assertEqual(self.server.seen, [], "no call is made while paused")
        self.assertIn("bench", (self.state / store.PAUSE).read_text())
        self.assertIn("paused until", self.line)
        self.assertEqual((self.tick(2), self.due()), (11, [("search.exact", "bad")]))
        self.assertFalse((self.state / store.PAUSE).exists())

    def test_an_overlong_pause_alerts_and_does_not_silence(self):
        self.tick()
        self.replies["search.exact"]["results"] = []
        self.pause(until=self.now + 5 * 3600)
        self.assertEqual((self.tick(), self.due()),
                         (11, [("engine.pause", "bad")]))
        self.tick(2)
        self.assertEqual(self.due(), [("search.exact", "bad")])
        self.main("resume")
        self.tick()
        self.assertEqual(self.due(), [("engine.pause", "recovered")])

    def test_a_pause_renewed_over_the_limit_alerts(self):
        self.tick()
        for _ in range(20):
            self.pause()
            self.tick()
        self.assertEqual(self.due(), [("engine.pause", "bad")])
        self.assertGreater(self.entry("search.exact")["last_run"], START)

    def test_an_unparsable_pause_alerts_and_does_not_silence(self):
        for text in ("", "{", "[]", '{"since": 1, "until": "later", "reason": "x"}',
                     '{"since": NaN, "until": NaN, "reason": "x"}'):
            with self.subTest(text):
                self.setUp()
                self.tick()
                self.pause(text)
                self.assertEqual((self.tick(2), self.due()),
                                 (11, [("engine.pause", "bad")]))
                self.assertEqual(self.entry("search.exact")["last_run"], self.now - TICK)

    def test_no_alert_quotes_the_reason_of_a_pause(self):
        self.now = time.time()
        reason = "upgrade of trusty-memory and trusty-search"
        for minutes, change in (("300", "bad"), ("30", "recovered")):
            self.assertEqual(self.main("pause", "--minutes", minutes, "--reason", reason), 0)
            self.tick(step=1)
            self.assertNotIn("upgrade", (self.state / store.ALERTS).read_text())
            self.assertEqual(self.due(), [("engine.pause", change)])
            self.assertEqual(json.loads((self.state / store.PAUSE).read_text())["reason"], reason)

    def test_the_pause_command(self):
        self.now = time.time()
        self.set_at("search.exact", "meta.last_indexed", store.iso(self.now))
        self.assertEqual(self.main("pause", "--minutes", "30", "--reason", "bench"), 0)
        self.assertEqual(self.tick(), 10)
        self.assertIn("paused until", self.line)


class Delivery(unittest.TestCase):
    def test_messages_of_one_check_arrive_in_order(self):
        good = subprocess.CompletedProcess([], 0)
        for failure in (subprocess.CompletedProcess([], 2, "", "no"), subprocess.TimeoutExpired("x", 1)):
            with self.subTest(failure), tempfile.TemporaryDirectory() as tmp:
                Path(tmp, store.ALERTS).write_text("".join(json.dumps(
                    {"id": i, "check": i[0], "change": "bad", "text": "x"}) + "\n" for i in ("a1", "a2", "b1")))
                argv = ["x", "--state-dir", tmp, "--bin", "/bin/sh", "--inbox", tmp]
                with unittest.mock.patch.object(sys, "argv", argv), unittest.mock.patch.object(
                        deliver.subprocess, "run", side_effect=[failure, good, good, good]) as run:
                    self.assertEqual([deliver.main(), deliver.main()], [20, 0])
                self.assertEqual([c.args[0][-1][-4:] for c in run.call_args_list],
                                 ["[a1]", "[b1]", "[a1]", "[a2]"])


if __name__ == "__main__":
    unittest.main()
