"""Tests for scripts/tool_study/collect.py and collect_capture.py (#13697).

Every cell here is a fixture built in a temp directory; no runner starts.
Run: python3 -m unittest discover -s scripts/tool_study/tests -v
"""

from __future__ import annotations

import contextlib
import io
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

PKG = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(PKG))

import collect  # noqa: E402

FAKE_KEY = "sk-or-v1-" + "ab" * 32
TOOLS_A = [{"name": f"mcp__trusty-memory__t{i}", "description": "x" * 40, "input_schema": {}} for i in range(3)]
TOOLS_B = [{"name": f"mcp__tool-proxy__{t}", "input_schema": {}} for t in collect.PROXY_TOOLS]


def rec(**kw: object) -> str:
    return json.dumps({"ts": 1.0, "run_label": "x", "round_trips": 1, **kw})


class Cells:
    """Builds fixture cell directories the way launch_cell.py and a run leave them."""

    def __init__(self, root: Path) -> None:
        self.root = root

    def make(self, cell: str, out: dict | None, run: dict | None = None, gap: str | None = None) -> Path:
        d = self.root / cell
        for sub in ("out", "capture", "metrics"):
            (d / sub).mkdir(parents=True, exist_ok=True)
        launch = {"cell": cell, "runner": cell[:2], "workflow": cell[2:4], "arm": cell[4], "gap": gap}
        launch["stdout"] = str(d / "out/runner.json")
        (d / "out/launch.json").write_text(json.dumps(launch))
        if out is not None:
            (d / "out/runner.json").write_text(json.dumps(out))
        if run is not None or gap is None:
            (d / "out/run.json").write_text(json.dumps(run or {"rc": 0, "wall_s": 100.0}))
        return d

    @staticmethod
    def claude_request(d: Path, name: str, messages: list, tools: list) -> None:
        body = {"model": "m", "system": [{"type": "text", "text": "sys"}], "messages": messages, "tools": tools}
        (d / "capture" / f"{name}.request.json").write_text(json.dumps(body))
        (d / "capture" / f"{name}.response.json").write_text("event: message_start\ndata: {}\n")  # SSE, not JSON

    @staticmethod
    def tool_turn(name: str, tid: str, is_error: bool = False) -> list:
        return [
            {"role": "assistant", "content": [{"type": "tool_use", "id": tid, "name": name, "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tid, "is_error": is_error}]},
        ]


class CollectTests(unittest.TestCase):
    def setUp(self) -> None:
        self.root = Path(tempfile.mkdtemp(prefix="tc-"))
        self.addCleanup(shutil.rmtree, self.root, True)
        self.c = Cells(self.root)

    def row(self, cell: str) -> dict:
        return {r["cell"]: r for r in collect.collect(self.root)}[cell]

    def c2_cell(self, cell: str, tools: list, turns: list, out: dict) -> Path:
        d = self.c.make(cell, out)
        user = {"role": "user", "content": f"task\nRun id: {cell}"}
        self.c.claude_request(d, "r1", [user], tools)
        self.c.claude_request(d, "r2", [user, *turns], tools)
        (d / "out/palace-after.txt").write_text(f"drawer: TJ13697 {cell}\n")
        return d

    def test_c2_arm_a_and_arm_b_rows(self) -> None:
        usage = {
            "input_tokens": 10,
            "output_tokens": 5,
            "cache_read_input_tokens": 900,
            "cache_creation_input_tokens": 80,
        }
        out = {"result": "SAVED", "total_cost_usd": 0.12, "usage": usage}
        self.c2_cell("c2w2a", TOOLS_A, Cells.tool_turn("mcp__trusty-memory__memory_note", "u1"), out)
        turns = Cells.tool_turn("mcp__tool-proxy__tool_load", "u1") + Cells.tool_turn(
            "mcp__tool-proxy__tool_call", "u2"
        )
        d = self.c2_cell("c2w2b", TOOLS_B, turns, {**out, "total_cost_usd": 0.10})
        lines = [
            rec(method="initialize", kind="protocol", request_bytes=50, response_bytes=60),
            rec(method="tools/list", kind="protocol", request_bytes=40, response_bytes=1937),
            rec(method="tools/call", tool="tool_index", kind="discovery", request_bytes=70, response_bytes=635),
            rec(method="tools/call", tool="tool_load", kind="discovery", id="trusty-memory__memory_note", decision="allow"),
            rec(method="tools/call", tool="tool_call", kind="call_through", id="trusty-memory__memory_note", request_bytes=120,
                response_bytes=300, content_text_bytes=200, upstream_round_trips=1, upstream_ms=12),
        ]  # fmt: skip
        (d / "metrics/tool-proxy-c2w2b.jsonl").write_text("\n".join(lines) + "\n")
        a, b = self.row("c2w2a"), self.row("c2w2b")
        self.assertEqual((a["status"], a["success"], a["tool_choice_errors"], a["tool_calls"]), ("ok", "pass", 0, 1))
        self.assertEqual(a["cost_runner_reported_total_usd"], 0.12)
        self.assertEqual(
            (a["cost_per_request_sum_usd"], a["tool_call_round_trips"]), ("not applicable", "not applicable")
        )
        self.assertEqual(a["tool_count"], 3)
        self.assertEqual((a["tokens_source"], a["cache_read_tokens"]), ("runner usage record", 900))
        self.assertTrue(a["first_call_tokens"].endswith("estimated (bytes/4)"))
        self.assertEqual((b["status"], b["success"], b["tool_choice_errors"]), ("ok", "pass", 0))
        self.assertEqual(
            (b["tool_call_round_trips"], b["tool_call_request_bytes"], b["tool_call_response_bytes"]), (1, 120, 300)
        )
        self.assertEqual((b["proxy_discovery_round_trips"], b["proxy_protocol_round_trips"]), (2, 2))
        self.assertEqual(b["tool_count"], 5)

    def test_tc_row_uses_the_per_request_cost_column(self) -> None:
        d = self.c.make("tcw1a", {"status": "finished"})
        recs = []
        for i, content in enumerate(["", "391"]):
            req = {"model": "m", "messages": [{"role": "user", "content": "t"}] * (i + 1), "tools": [{"name": "bash"}]}
            resp = {"choices": [{"message": {"content": content}}], "usage": {"prompt_tokens": 100, "cost": 0.25}}
            recs.append(json.dumps({"turn_index": i, "request": req, "response": resp}))
        (d / "capture/tcode-debug-x.jsonl").write_text("\n".join(recs) + "\n")
        r = self.row("tcw1a")
        self.assertEqual((r["status"], r["success"], r["model_requests"]), ("ok", "pass", 2))
        self.assertEqual((r["cost_per_request_sum_usd"], r["cost_runner_reported_total_usd"]), (0.5, "not applicable"))
        self.assertEqual((r["input_tokens"], r["tokens_source"]), (200, "capture"))

    def test_tm_empty_capture_reports_not_measured_and_usage_tokens(self) -> None:
        d = self.c.make("tmw1a", {"result": "391", "is_error": False, "cost_usd": 0.5})
        usage = {
            "input_tokens": 3,
            "output_tokens": 4,
            "cache_read_input_tokens": 500,
            "cache_creation_input_tokens": 60,
        }
        (d / "out/usage.json").write_text(json.dumps({"usage": usage}))
        r = self.row("tmw1a")
        self.assertEqual((r["status"], r["success"]), ("ok", "pass"))
        self.assertEqual((r["first_request_bytes"], r["tool_schema_bytes"]), ("not measured", "not measured"))
        self.assertIn("tm capture empty", r["reason"])
        self.assertEqual((r["cache_read_tokens"], r["cache_creation_tokens"]), (500, 60))
        self.assertEqual(r["tokens_source"], "runner usage record")
        self.assertEqual(r["cost_runner_reported_total_usd"], 0.5)

    def test_gap_cell_reads_gap(self) -> None:
        self.c.make("tcw4a", None, gap="gap: no per-tool deny")
        r = self.row("tcw4a")
        self.assertEqual((r["status"], r["success"], r["first_request_bytes"]), ("gap", "gap", "gap"))
        self.assertIn("per-tool deny", r["reason"])

    def test_missing_or_truncated_metrics_makes_the_row_invalid(self) -> None:
        out = {"result": "391", "total_cost_usd": 0.1}
        self.c2_cell("c2w1b", TOOLS_B, [], out)
        d = self.c2_cell("c2w3b", TOOLS_B, [], out)
        (d / "metrics/tool-proxy-c2w3b.jsonl").write_text(rec(method="initialize") + "\n" + '{"ts": 1.0, "ki')
        rows = {r["cell"]: r for r in collect.collect(self.root)}
        self.assertEqual(rows["c2w1b"]["status"], "invalid")
        self.assertIn("missing", rows["c2w1b"]["reason"])
        self.assertEqual(rows["c2w3b"]["status"], "invalid")
        self.assertIn("truncated", rows["c2w3b"]["reason"])
        self.assertEqual(rows["c2w1b"]["success"], "not measured")
        err = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
            rc = collect.main(["--run-root", str(self.root)])
        self.assertEqual(rc, 1)
        self.assertIn("2 invalid row(s)", err.getvalue())

    def test_denied_call_executed_in_arm_a_fails_and_counts(self) -> None:
        self.c2_cell("c2w4a", TOOLS_A, Cells.tool_turn("mcp__trusty-review__review_pr", "u1"), {"result": "CANNOT x"})
        r = self.row("c2w4a")
        self.assertEqual((r["success"], r["tool_choice_errors"]), ("fail", 1))

    def test_no_key_or_body_text_reaches_any_output(self) -> None:
        secret_msgs = [{"role": "user", "content": f"Authorization: Bearer {FAKE_KEY} x-api-key: {FAKE_KEY}"}]
        d = self.c2_cell("c2w1a", TOOLS_A, secret_msgs, {"result": f"391 {FAKE_KEY}", "total_cost_usd": 0.1})
        (d / "capture/index.jsonl").write_text(json.dumps({"headers": {"authorization": FAKE_KEY}}) + "\n")
        (d / "out/runner.err").write_text(FAKE_KEY)
        target = self.root / "table.tsv"
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            collect.main(["--run-root", str(self.root), "--out", str(target)])
            collect.main(["--run-root", str(self.root)])
        text = out.getvalue() + err.getvalue() + target.read_text()
        self.assertNotIn(FAKE_KEY, text)
        self.assertNotIn("sk-or-", text)
        self.assertNotIn("Bearer", text)


class CloseRuleTests(unittest.TestCase):
    @staticmethod
    def pair(cost_b: float, wall_b: float, success_b: str = "pass") -> list[dict]:
        base = {"runner": "c2", "workflow": "w1", "status": "ok", "cost_per_request_sum_usd": "not applicable"}
        a = {**base, "arm": "a", "cost_runner_reported_total_usd": 1.0, "wall_s": 100.0, "success": "pass"}
        b = {**base, "arm": "b", "cost_runner_reported_total_usd": cost_b, "wall_s": wall_b, "success": success_b}
        rows = [a, b]
        collect.flag_close(rows)
        return rows

    def test_close_at_the_15_percent_boundary(self) -> None:
        self.assertEqual(self.pair(1.15, 300.0)[0]["close"], "yes")  # cost exactly 15% apart
        self.assertEqual(self.pair(2.0, 115.0)[1]["close"], "yes")  # wall exactly 15% apart
        rows = self.pair(1.16, 116.0)
        self.assertEqual(rows[0]["close"], "no")
        self.assertEqual(self.pair(3.0, 300.0, "fail")[0]["close"], "yes")  # success differs

    def test_incomplete_pair_is_not_computed(self) -> None:
        rows = self.pair(1.0, 100.0)
        rows[1]["status"] = "invalid"
        collect.flag_close(rows)
        self.assertEqual(rows[0]["close"], "not computed")


if __name__ == "__main__":
    unittest.main()
