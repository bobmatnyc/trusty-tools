"""Tests for scripts/bench_idle_eviction_14094.py: no result is built on a failed warm search (#14094).

Why: a warm search that failed or came back empty became the reference top-k, so an
equally failed search after eviction counted as a match and `correctness.ok` was true.
What: main() runs end to end with the daemon, the CLI, the corpus clone and /proc
replaced by fakes; each case scripts the search responses.
Run: python3 -m unittest discover -s scripts/tests -p 'test_bench_idle_eviction_14094.py'
"""
import contextlib
import importlib.util
import io
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS = Path(__file__).resolve().parents[1]
_spec = importlib.util.spec_from_file_location("bench_14094_under_test", SCRIPTS / "bench_idle_eviction_14094.py")
M = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(M)

REPS = 2
WARM_SEARCHES = REPS * len(M.QUERIES)

# (exit code, stdout, stderr) of a bad search.
NON_ZERO = (3, "", "boom: socket closed")
UNPARSABLE = (0, "not json", "")
EMPTY = (0, json.dumps({"results": []}), "")


class FakeSampler(M.Sampler):
    """The real sampler thread with the /proc read replaced."""

    def read(self):
        return {"t": M.time.time(), "daemon": {"rss": 100, "rss_anon": 50, "hwm": 200}, "sidecar_rss": 10}


class Bench:
    """One main() run on fakes; `override(arm, n, query)` may replace an arm's n-th search (0-based)."""

    def __init__(self, tmp, override=lambda arm, n, query: None):
        self.dir, self.override = Path(tmp), override
        self.out = self.dir / "result.json"
        self.started, self.stopped, self.samplers = [], [], []
        self.searches = {"baseline": 0, "candidate": 0}
        self.markers = 0

    def cli(self, arm, argv):
        if argv[0] == "index-status":
            body = {"status": "ready", "stages": {"semantic": {"status": "ready"}}, "chunk_count": 7}
            return 0, json.dumps(body), ""
        if "search" not in argv:
            return 0, "{}", ""
        query, n = argv[argv.index("search") + 1], self.searches[arm.name]
        self.searches[arm.name] += 1
        good = (0, json.dumps({"results": [{"id": f"id of {query}"}]}), "")
        return self.override(arm.name, n, query) or good

    def start(self, arm):
        self.started.append(arm.name)
        return 4242

    def marker_count(self):
        self.markers += 1
        return self.markers

    def sampler(self, pid):
        self.samplers.append(FakeSampler(pid))
        return self.samplers[-1]

    def run(self):
        for name in ("trusty-search", "trusty-embedderd"):
            (self.dir / name).touch()
        binary = str(self.dir / "trusty-search")
        argv = ["bench", "--baseline-bin", binary, "--candidate-bin", binary,
                "--work-dir", str(self.dir / "work"), "--out", str(self.out),
                "--reps", str(REPS), "--cycles", "1", "--settle-secs", "0",
                "--probe-interval", "0", "--probe-timeout", "0"]
        fake_arm = {
            "cli": lambda arm, *a, timeout=600: subprocess.CompletedProcess(a, *self.cli(arm, a)),
            "start": lambda arm: self.start(arm),
            "stop": lambda arm: self.stopped.append(arm.name),
            "marker_count": lambda _arm: self.marker_count(),
        }
        with mock.patch.multiple(M.Arm, **fake_arm), \
                mock.patch.object(M, "Sampler", self.sampler), \
                mock.patch.object(M, "prepare_corpus", lambda work, _sha: work), \
                mock.patch.object(sys, "platform", "linux"), \
                mock.patch.object(sys, "argv", argv), \
                contextlib.redirect_stdout(io.StringIO()):
            M.main()


class BenchTests(unittest.TestCase):
    def bench(self, override=lambda arm, n, query: None):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        return Bench(tmp.name, override)

    def assert_all_stopped(self, bench, arms):
        self.assertEqual(bench.started, arms)
        self.assertEqual(bench.stopped, arms)
        self.assertEqual(len(bench.samplers), len(arms))
        self.assertFalse(any(s.is_alive() for s in bench.samplers))

    def test_failed_or_empty_warm_search_stops_the_run(self):
        cases = [
            ("non-zero exit", "baseline", 0, NON_ZERO, ["exit code 3", "boom: socket closed"]),
            ("unparsable JSON", "baseline", 0, UNPARSABLE, ["unparsable JSON"]),
            ("empty results", "baseline", 0, EMPTY, ["empty results"]),
            ("later rep", "baseline", len(M.QUERIES) + 3, NON_ZERO, ["exit code 3", "rep 2"]),
            ("candidate arm", "candidate", 1, EMPTY, ["empty results"]),
        ]
        for label, bad_arm, bad_n, reply, causes in cases:
            with self.subTest(label):
                bench = self.bench(lambda arm, n, _q: reply if (arm, n) == (bad_arm, bad_n) else None)
                # Uncaught in the script, so its exit status is 1.
                with self.assertRaises(RuntimeError) as caught:
                    bench.run()
                for part in [bad_arm, M.QUERIES[bad_n % len(M.QUERIES)], *causes]:
                    self.assertIn(part, str(caught.exception))
                self.assertFalse(bench.out.exists())
                self.assertEqual(bench.searches[bad_arm], bad_n + 1)
                self.assert_all_stopped(bench, ["baseline"] if bad_arm == "baseline" else ["baseline", "candidate"])

    def test_every_search_failing_writes_no_result(self):
        for reply in (NON_ZERO, UNPARSABLE, EMPTY):
            with self.subTest(reply=reply):
                bench = self.bench(lambda _arm, _n, _q: reply)
                with self.assertRaises(RuntimeError):
                    bench.run()
                self.assertFalse(bench.out.exists())

    def test_good_searches_yield_a_result(self):
        bench = self.bench()
        bench.run()
        result = json.loads(bench.out.read_text(encoding="utf-8"))
        for arm in ("baseline", "candidate"):
            self.assertEqual(result[arm]["warm_query_ms"]["n"], WARM_SEARCHES)
            self.assertEqual(result[arm]["correctness"],
                             {"topk_mismatches": 0, "compared": len(M.QUERIES), "ok": True})
        self.assert_all_stopped(bench, ["baseline", "candidate"])

    def test_failures_after_eviction_stay_recorded_data(self):
        for reply in (NON_ZERO, UNPARSABLE, EMPTY):
            with self.subTest(reply=reply):
                bench = self.bench(lambda _arm, n, _q: reply if n >= WARM_SEARCHES else None)
                bench.run()
                got = json.loads(bench.out.read_text(encoding="utf-8"))["candidate"]
                self.assertEqual(got["correctness"]["topk_mismatches"], len(M.QUERIES))
                self.assertFalse(got["correctness"]["ok"])
                self.assertEqual(got["first_query_after_eviction_ms"]["time_to_complete_results"]["never_complete"], 1)
                self.assertEqual(len(got["cycles"][0]["first_query_probe"]["degraded_responses"]), 1)


if __name__ == "__main__":
    unittest.main()
