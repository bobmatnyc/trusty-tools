"""metrics.json schema 1 rules (#14140).

Why: the driver is the only writer of the file the Cloud Sessions page
reads; these tests hold it to docs/reference/tc-run-result-format.md.
Test: this file.
"""
# #14140: metrics tests.

import json
import re
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
DOC = HERE.parents[2] / "docs" / "reference" / "tc-run-result-format.md"

from tc_run import measurements, metrics  # noqa: E402


def doc_example():
    text = DOC.read_text()
    return json.loads(re.search(r"## Example.*?```json\n(.*?)```", text, re.S).group(1))


def keys(value):
    return {k: keys(v) for k, v in value.items()} if isinstance(value, dict) else None


def state(**over):
    base = {
        "run_id": "r-1", "repo": "example/repo", "sha": "0123abc", "task": "t", "session_id": "s-1",
        "node_provider": "evo", "node_instance_type": "container", "node_region": "local",
        "node_status": "active", "budget_usd": 5.0, "compute_usd": 0.0,
        "times": {"started": "2026-12-23T21:05:00.000Z", "checkout_done": None, "ended": None},
        "tasks": [{"started": "2026-12-23T21:06:00.000Z", "ended": None, "status": "running"}],
    }
    base.update(over)
    return base


def turn(role, prompt, completion, cost=None):
    return {"role": role, "model": "bedrock/us.amazon.ergo-1.0",
            "usage": {"prompt_tokens": prompt, "completion_tokens": completion,
                      "cache_read_tokens": 0, "cache_creation_tokens": 0, "cost_usd": cost}}


class MetricsTest(unittest.TestCase):
    def test_reference_keys_match_the_doc_example(self):
        self.assertEqual(keys(metrics.REFERENCE_KEYS), keys(doc_example()))

    def test_the_doc_example_passes_validation(self):
        self.assertEqual(metrics.validate(doc_example()), [])

    def test_unknown_values_are_strings_and_known_usd_is_a_number(self):
        doc = metrics.build(state(session_id=None), [], None)
        self.assertEqual(metrics.validate(doc), [])
        self.assertEqual(doc["run"]["session_id"], "unknown")
        self.assertEqual(doc["calls"], "unknown")
        self.assertEqual(doc["times"]["checkout_done"], "unknown")
        self.assertEqual(doc["usage"]["coder"]["turns"], "unknown")
        self.assertEqual(doc["run"]["accepted"], "unknown")
        self.assertEqual(doc["test"], {"command": "unknown", "exit_code": "unknown"})
        self.assertEqual(doc["teardown"], {"result": "unknown", "leftover": "unknown"})
        self.assertIsInstance(doc["cost"]["known_usd"], float)
        self.assertNotIn("null", json.dumps(doc))

    def test_a_total_with_an_unknown_part_is_unknown(self):
        transcript = {"turns": [turn("pm", 100, 10, 0.01), turn("pm", 0, 0), turn("coder", 50, 5, 0.002)]}
        doc = metrics.build(state(), [], transcript)
        self.assertEqual(doc["usage"]["pm"]["turns"], 2)
        self.assertEqual(doc["usage"]["pm"]["input_tokens"], "unknown")  # the 0/0 turn
        self.assertEqual(doc["usage"]["coder"]["input_tokens"], 50)
        self.assertEqual(doc["cost"]["pm_usd"], "unknown")
        self.assertEqual(doc["cost"]["coder_usd"], 0.002)
        self.assertEqual(doc["cost"]["model_usd"], "unknown")
        self.assertEqual(doc["cost"]["total_usd"], "unknown")
        self.assertEqual(doc["cost"]["known_usd"], 0.002)  # lower bound: coder + compute
        self.assertEqual(doc["reconciliation"]["transcript_tokens"], "unknown")
        self.assertEqual(metrics.validate(doc), [])

    def test_known_parts_add_up(self):
        transcript = {"turns": [turn("pm", 100, 10, 0.01), turn("coder", 50, 5, 0.002)]}
        for t in transcript["turns"]:  # #14139: reported cache counts; a cache 0 is unknown
            t["usage"].update(cache_read_tokens=3, cache_creation_tokens=2)
        doc = metrics.build(state(compute_usd=0.5), [], transcript)
        self.assertEqual(doc["cost"]["model_usd"], 0.012)
        self.assertEqual(doc["cost"]["total_usd"], 0.512)
        self.assertEqual(doc["cost"]["budget_left_usd"], 4.488)
        self.assertEqual(doc["reconciliation"]["transcript_tokens"], 175)

    def test_a_zero_token_call_is_unknown(self):
        events = [{"seq": 1, "at": "2026-12-23T21:07:00.000Z", "kind": "llm_responded",
                   "event": {"role": "pm", "model": "m", "prompt_tokens": 0, "completion_tokens": 0,
                             "cache_read_tokens": 0, "cache_write_tokens": 0, "latency_ms": 7,
                             "result": "failed"}}]
        doc = metrics.build(state(), events, None)
        call = doc["calls"][0]
        self.assertEqual([call[k] for k in ("input_tokens", "output_tokens", "cache_read_tokens")],
                         ["unknown"] * 3)
        self.assertEqual(call["latency_ms"], 7)
        self.assertEqual(doc["times"]["first_response"], "2026-12-23T21:07:00.000Z")

    def test_a_transcript_flagged_unknown_makes_usage_and_cost_unknown(self):
        # #14139: a cut-off or failed call has no turn; only the record's flag says the totals are open.
        turns = [turn("pm", 100, 10, 0.01), turn("coder", 50, 5, 0.002)]
        for flag in ({"tokens_unknown": True, "cost_usd": None}, {"uncertain_calls": 1}):
            doc = metrics.build(state(compute_usd=0.5), [], {"turns": turns, **flag})
            for role in ("pm", "coder"):
                self.assertEqual(doc["usage"][role]["turns"], 1, flag)
                for key in metrics.ROLE_KEYS[1:]:
                    self.assertEqual(doc["usage"][role][key], "unknown", (flag, role, key))
            for key in ("pm_usd", "coder_usd", "model_usd", "total_usd", "budget_left_usd"):
                self.assertEqual(doc["cost"][key], "unknown", (flag, key))
            self.assertEqual(doc["reconciliation"]["transcript_tokens"], "unknown", flag)
            self.assertEqual(doc["cost"]["known_usd"], 0.512, flag)  # still a lower bound
            self.assertEqual(metrics.validate(doc), [], flag)

    def test_a_cache_count_of_zero_on_a_counted_call_is_unknown(self):
        # #14139: the shared usage type stores a missing cache count as 0, so a 0 is not a measurement.
        cached = turn("pm", 100, 10, 0.01)
        cached["usage"].update(cache_read_tokens=30, cache_creation_tokens=7)
        doc = metrics.build(state(), [], {"turns": [cached, turn("pm", 100, 10, 0.01)]})
        self.assertEqual(doc["usage"]["pm"]["input_tokens"], 200)
        self.assertEqual(doc["usage"]["pm"]["cache_read_tokens"], "unknown")
        self.assertEqual(doc["usage"]["pm"]["cache_write_tokens"], "unknown")
        doc = metrics.build(state(), [], {"turns": [cached, cached]})
        self.assertEqual(doc["usage"]["pm"]["cache_read_tokens"], 60)  # control: reported counts add up
        events = [{"seq": 1, "at": "2026-12-23T21:07:00.000Z", "kind": "llm_responded",
                   "event": {"role": "pm", "model": "m", "prompt_tokens": 40, "completion_tokens": 4,
                             "cache_read_tokens": 0, "cache_write_tokens": 3, "latency_ms": 7,
                             "result": "ok"}}]
        call = metrics.build(state(), events, None)["calls"][0]
        self.assertEqual([call[k] for k in ("input_tokens", "cache_read_tokens", "cache_write_tokens")],
                         [40, "unknown", 3])

    def test_a_transcript_saved_before_a_stopped_follow_up_task_is_unknown(self):
        # #14139: task 2 stops mid-call; the only transcript is the one saved after task 1.
        import tempfile
        from pathlib import Path as P

        from tc_run import ops
        from tc_run.rundir import RunDir

        rd = RunDir(P(tempfile.mkdtemp(prefix="tcm", dir="/tmp")))
        self.addCleanup(__import__("shutil").rmtree, rd.path, True)

        class Pipe:
            closed = False

            def call(self, method, params):
                return {"session_id": "s-1", "turns": [turn("pm", 100, 10, 0.01)]}

        st = state(compute_usd=0.0, tasks=[{"started": "2026-12-23T21:06:00.000Z",
                                            "ended": "2026-12-23T21:07:00.000Z", "status": "done"}])
        ops.fetch_transcript(Pipe(), st, rd)
        one = metrics.write(rd, st, [], ops.load_transcript(rd))
        self.assertEqual(one["usage"]["pm"]["input_tokens"], 100, "control: one task is unchanged")
        self.assertEqual(one["cost"]["model_usd"], 0.01, "control: one task is unchanged")
        st["tasks"].append({"started": "2026-12-23T21:08:00.000Z", "ended": "2026-12-23T21:09:00.000Z",
                            "status": "failed"})
        metrics.write(rd, st, [], ops.load_transcript(rd))
        doc = json.loads(rd.metrics.read_text())
        self.assertEqual(doc["usage"]["pm"]["input_tokens"], "unknown")
        for role in ("pm", "coder"):  # #14139: task 2's turns are not in the copy either
            self.assertEqual(doc["usage"][role]["turns"], "unknown", role)
        for key in ("pm_usd", "model_usd", "total_usd"):
            self.assertEqual(doc["cost"][key], "unknown", key)

    def test_validate_refuses_null_and_a_wrong_total(self):
        doc = metrics.build(state(), [], None)
        doc["times"]["ended"] = None
        doc["cost"]["total_usd"] = 0
        problems = metrics.validate(doc)
        self.assertTrue(any("times.ended" in p for p in problems), problems)
        self.assertTrue(any("total_usd" in p for p in problems), problems)

    def test_validate_refuses_an_extra_schema_key(self):
        doc = metrics.build(state(), [], None)
        doc["run"]["extra"] = 1
        self.assertIn("key set differs from schema 1", metrics.validate(doc))


class MeasurementsTest(unittest.TestCase):
    def test_not_measured_is_unknown_and_the_file_validates(self):
        doc = measurements.build(state(session_id=None), [])
        self.assertEqual(measurements.validate(doc), [])
        self.assertEqual(doc["schema_version"], 1)
        self.assertEqual(doc["model_calls"], "unknown")
        self.assertEqual(doc["container"]["nr_throttled"], "unknown")
        self.assertEqual(doc["phases_ms"]["model"], "unknown")  # the task has not ended
        self.assertNotIn("null", json.dumps(doc))

    def test_sampled_peaks_and_call_latency_are_reported(self):
        st = state(stats={"samples": 3, "peak_cpu_pct": 80.5, "peak_mem_bytes": 300, "nr_throttled": 4,
                          "throttled_usec": 900, "nr_periods": 50, "memory_peak": 310})
        events = [{"seq": 1, "at": "2026-12-23T21:07:00.000Z", "kind": "llm_responded",
                   "event": {"role": "coder", "call_id": "c1", "model": "m", "latency_ms": 1200,
                             "result": "ok"}}]
        doc = measurements.build(st, events)
        self.assertEqual(doc["container"]["nr_throttled"], 4)
        self.assertEqual(doc["container"]["cgroup_memory_peak_bytes"], 310)
        self.assertEqual(doc["model_latency"], {"calls": 1, "p50_ms": 1200, "max_ms": 1200, "sum_ms": 1200})
        self.assertEqual(measurements.validate(doc), [])

    def test_validate_refuses_null(self):
        doc = measurements.build(state(), [])
        doc["tree"]["pinned"] = None
        self.assertTrue(measurements.validate(doc))


if __name__ == "__main__":
    unittest.main()
