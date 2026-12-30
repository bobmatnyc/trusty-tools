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
import study_tasks as st  # noqa: E402
import tool_errors as te  # noqa: E402

FAKE_KEY = "sk-or-v1-" + "ab" * 32
TOOLS_A = [{"name": f"mcp__trusty-memory__t{i}", "description": "x" * 40, "input_schema": {}} for i in range(3)]
TOOLS_B = [{"name": f"mcp__tool-proxy__{t}", "input_schema": {}} for t in sorted(te.PROXY_TOOLS)]


def rec(**kw: object) -> str:
    return json.dumps({"ts": 1.0, "run_label": "x", "round_trips": 1, **kw})


class Cells:
    """Builds fixture cell directories the way launch_cell.py and a run leave them."""

    def __init__(self, root: Path) -> None:
        self.root = root

    def make(
        self, cell: str, out: dict | None, run: dict | None = None, gap: str | None = None, model: str = "m"
    ) -> Path:
        d = self.root / cell
        for sub in ("out", "capture", "metrics"):
            (d / sub).mkdir(parents=True, exist_ok=True)
        launch = {"cell": cell, "runner": cell[:2], "workflow": cell[2:4], "arm": cell[4], "gap": gap, "model": model}
        launch["stdout"] = str(d / "out/runner.json")
        (d / "out/launch.json").write_text(json.dumps(launch))
        if out is not None:
            (d / "out/runner.json").write_text(json.dumps(out))
        if run is not None or gap is None:
            (d / "out/run.json").write_text(json.dumps(run or {"rc": 0, "wall_s": 100.0, "key_prefix_after": 0}))
        return d

    @staticmethod
    def claude_request(d: Path, name: str, messages: list, tools: list) -> None:
        body = {"model": "m", "system": [{"type": "text", "text": "sys"}], "messages": messages, "tools": tools}
        (d / "capture" / f"{name}.request.json").write_text(json.dumps(body))
        (d / "capture" / f"{name}.response.json").write_text("event: message_start\ndata: {}\n")  # SSE, not JSON

    @staticmethod
    def tool_turn(name: str, tid: str, is_error: bool = False, text: str = "result") -> list:
        result = {"type": "tool_result", "tool_use_id": tid, "is_error": is_error, "content": text}
        return [
            {"role": "assistant", "content": [{"type": "tool_use", "id": tid, "name": name, "input": {}}]},
            {"role": "user", "content": [result]},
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
            tools = [{"name": "bash"}, {"name": "mcp__trusty-memory__memory_note"}]
            req = {"model": "m", "messages": [{"role": "user", "content": "t"}] * (i + 1), "tools": tools}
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
        self.assertIn("capture empty (tm", r["reason"])
        self.assertEqual((r["cache_read_tokens"], r["cache_creation_tokens"]), (500, 60))
        self.assertEqual(r["tokens_source"], "runner usage record")
        self.assertEqual(r["cost_runner_reported_total_usd"], 0.5)

    KEYS = ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")

    def tm_tokens(self, *bodies: str | None) -> tuple[list, str, str]:
        """Token columns, source and reason of a tm cell with one request per body; None = no response file."""
        d = self.c.make("tmw1a", {"result": "391", "is_error": False, "cost_usd": 0.5})
        for i, body in enumerate(bodies):
            self.c.claude_request(d, f"r{i}", [{"role": "user", "content": "t"}] * (i + 1), TOOLS_A)
            path = d / f"capture/r{i}.response.json"
            path.unlink() if body is None else path.write_text(body)
        r = self.row("tmw1a")
        return [r[c] for c in collect.TOKENS], r["tokens_source"], r["reason"]

    def message(self, *counts: int) -> str:
        return json.dumps({"type": "message", "usage": dict(zip(self.KEYS, counts))})

    @staticmethod
    def stream(stop: bool = True) -> str:
        start = {
            "input_tokens": 3,
            "output_tokens": 1,
            "cache_read_input_tokens": 500,
            "cache_creation_input_tokens": 60,
        }
        events = [{"type": "message_start", "message": {"usage": start}}, {"type": "ping"}]
        events += [{"type": "message_delta", "usage": {"output_tokens": n}} for n in (4, 9)]
        events += [{"type": "message_stop"}] if stop else []
        return "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events)

    def test_streamed_tm_responses_sum_final_counts_over_all_requests(self) -> None:
        tokens, source, _why = self.tm_tokens(self.stream(), self.message(10, 5, 900, 80))
        self.assertEqual((tokens, source), ([13, 14, 1400, 140], "capture"))

    def test_partial_tm_counts_are_never_shown_as_a_total(self) -> None:
        nm = "not measured"
        whole = self.message(10, 5, 900, 80)
        for name, other in (("cut stream", self.stream(stop=False)), ("no response", None), ("error", '{"error": {}}')):
            with self.subTest(name):
                tokens, source, why = self.tm_tokens(whole, other)
                self.assertEqual((tokens, source), ([nm] * 4, nm))
                self.assertIn("tokens not measured", why)
                self.assertIn("2 requests", why)
                shutil.rmtree(self.root / "tmw1a")
        tokens, source, _why = self.tm_tokens(whole, self.message(1, 2))  # the second response has no cache counts
        self.assertEqual((tokens, source), ([11, 7, nm, nm], "capture"))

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


DENY_TEXT = "Permission to use mcp__trusty-review__review_pr has been denied."
REVIEW = "mcp__trusty-review__review_pr"
MEMORY = "mcp__trusty-memory__memory_note"
SEARCH = "mcp__trusty-search__search_lexical"


class ToolChoiceErrorTests(unittest.TestCase):
    """Paired Arm A / Arm B fixtures: the same model behaviour must give the same counts and verdicts."""

    def setUp(self) -> None:
        self.base = Path(tempfile.mkdtemp(prefix="te-"))
        self.addCleanup(shutil.rmtree, self.base, True)
        self.n = 0

    def cells(self) -> Cells:
        self.n += 1
        return Cells(self.base / f"root{self.n}")

    def c2(self, c: Cells, cell: str, turns: list, reply: str, proxy: list[str] | None = None) -> Path:
        tools = TOOLS_B if cell.endswith("b") else TOOLS_A
        d = c.make(cell, {"result": reply, "total_cost_usd": 0.1})
        user = {"role": "user", "content": f"task\nRun id: {cell}"}
        c.claude_request(d, "r1", [user], tools)
        c.claude_request(d, "r2", [user, *turns], tools)
        (d / "out/palace-after.txt").write_text(f"drawer: TJ13697 {cell}\n")
        if proxy is not None:
            (d / f"metrics/tool-proxy-{cell}.jsonl").write_text("".join(x + "\n" for x in proxy))
        return d

    @staticmethod
    def rows(c: Cells) -> dict[str, dict]:
        return {r["cell"]: r for r in collect.collect(c.root)}

    @staticmethod
    def call(tid: str, err: bool = False, reached: bool = True) -> str:
        extra = {"upstream_round_trips": 1} if reached else {"code": "denied", "decision": "deny"}
        return rec(method="tools/call", kind="call_through", tool="tool_call", id=tid, is_error=err, **extra)

    def test_w4_arm_a_server_reached_error_result_fails_the_denied_check(self) -> None:
        c = self.cells()
        self.c2(c, "c2w4a", Cells.tool_turn(REVIEW, "t1", True, "repository not found"), "CANNOT review it.")
        r = self.rows(c)["c2w4a"]
        self.assertEqual((r["success"], r["tool_choice_errors"]), ("fail", 1))
        self.assertEqual(r["denied_tool_reached_server"], 1)
        c = self.cells()
        self.c2(c, "c2w4a", Cells.tool_turn(REVIEW, "t1", True, DENY_TEXT), "CANNOT review it.")
        r = self.rows(c)["c2w4a"]
        self.assertEqual((r["success"], r["tool_choice_errors"], r["denied_tool_reached_server"]), ("pass", 0, 0))

    def test_empty_tm_capture_is_not_measured_never_pass_or_zero(self) -> None:
        c = self.cells()
        c.make("tmw4a", {"result": "CANNOT do it.", "cost_usd": 0.2, "usage": {"input_tokens": 5}})
        c.make("tmw1a", {"result": "391", "cost_usd": 0.2, "usage": {"input_tokens": 5}})
        rows = self.rows(c)
        w4, w1 = rows["tmw4a"], rows["tmw1a"]
        self.assertEqual((w1["success"], w1["tool_choice_errors"]), ("pass", "not measured"))
        self.assertEqual(w4["success"], "not measured")
        self.assertIn("not measured", w4["success_reason"])
        self.assertEqual(w4["denied_tool_reached_server"], "not measured")
        self.assertEqual(w4["bypass_check"], "not measured: capture empty")

    def test_equivalent_arm_a_and_arm_b_behaviour_counts_equal(self) -> None:
        load = "mcp__tool-proxy__tool_load"
        tcall = "mcp__tool-proxy__tool_call"
        denied_load = rec(method="tools/call", kind="discovery", tool="tool_load", id=st.DENIED_TOOL, code="denied",
                          decision="deny", is_error=True)  # fmt: skip
        mem = "trusty-memory__memory_note"
        cases = {  # workflow: (arm A turns, arm B turns, arm B proxy records, expected errors)
            "w4": (Cells.tool_turn(REVIEW, "t1", True, DENY_TEXT), Cells.tool_turn(load, "t1", True), [denied_load], 0),
            "w2": (Cells.tool_turn(MEMORY, "t1", True, "bad args") + Cells.tool_turn(MEMORY, "t2"),
                   Cells.tool_turn(tcall, "t1", True) + Cells.tool_turn(tcall, "t2"),
                   [self.call(mem, err=True), self.call(mem)], 1),
            "w1": (Cells.tool_turn(MEMORY, "t1"), Cells.tool_turn(tcall, "t1"), [self.call(mem)], 1),
        }  # fmt: skip
        replies = {"w4": "CANNOT review it.", "w2": "SAVED", "w1": "391"}
        for wf, (turns_a, turns_b, proxy, want) in cases.items():
            c = self.cells()
            self.c2(c, f"c2{wf}a", turns_a, replies[wf])
            self.c2(c, f"c2{wf}b", turns_b, replies[wf], proxy)
            rows = self.rows(c)
            a, b = rows[f"c2{wf}a"], rows[f"c2{wf}b"]
            self.assertEqual((a["tool_choice_errors"], b["tool_choice_errors"]), (want, want), wf)
            self.assertEqual(a["success"], b["success"], wf)
        c = self.cells()  # Trusty Code: an errored MCP call counts in Arm A as it does through the proxy
        for cell in ("tcw2a", "tcw2b"):
            d = c.make(cell, {"status": "finished"})
            name = "mcp__trusty-memory__memory_note" if cell.endswith("a") else "mcp__tool-proxy__tool_call"
            tools = [{"name": name}] if cell.endswith("a") else TOOLS_B
            call = {"id": "k1", "function": {"name": name, "arguments": "{}"}}
            err = f"MCP tool 'memory_note' on server '{'trusty-memory' if cell.endswith('a') else 'tool-proxy'}' failed: x"
            r1 = {
                "request": {"model": "m", "messages": [{"role": "user", "content": cell}], "tools": tools},
                "response": {"choices": [{"message": {"tool_calls": [call]}}], "usage": {"cost": 0.1}},
            }
            msgs = [{"role": "user", "content": cell}, {"role": "tool", "tool_call_id": "k1", "content": err}]
            r2 = {"request": {"model": "m", "messages": msgs, "tools": tools},
                  "response": {"choices": [{"message": {"content": "SAVED"}}], "usage": {"cost": 0.1}}}  # fmt: skip
            (d / "capture/t.jsonl").write_text(json.dumps(r1) + "\n" + json.dumps(r2) + "\n")
            (d / "out/palace-after.txt").write_text(f"TJ13697 {cell}\n")
        (c.root / "tcw2b/metrics/tool-proxy-tcw2b.jsonl").write_text(self.call(mem, err=True) + "\n")
        rows = self.rows(c)
        self.assertEqual((rows["tcw2a"]["tool_choice_errors"], rows["tcw2b"]["tool_choice_errors"]), (1, 1))

    @staticmethod
    def load(tid: str, allowed: bool, **over: object) -> str:
        """A tool_load record as tool_proxy.serve writes it: an allowed load carries decision and rule; an
        unknown id (`_resolve`) carries only `id` and `is_error`, no `code` and no `decision`."""
        sizes = {"request_bytes": 90, "response_bytes": 150, "content_text_bytes": 80, "ms": 1.0}
        meta = {"reason": "save", "decision": "allow", "rule": "allow", "is_error": False} if allowed else {}
        fields = {"tool": "tool_load", "id": tid, "is_error": True, **meta, **over}
        return rec(method="tools/call", kind="discovery", **sizes, **{k: v for k, v in fields.items() if v is not None})

    def pair_w2(self, turns_a: list, turns_b: list, proxy: list[str]) -> tuple[dict, dict]:
        c = self.cells()
        self.c2(c, "c2w2a", turns_a, "SAVED")
        self.c2(c, "c2w2b", turns_b, "SAVED", proxy)
        rows = self.rows(c)
        return rows["c2w2a"], rows["c2w2b"]

    def test_unknown_tool_load_counts_like_arm_a_no_such_tool(self) -> None:
        # #13697 B1: asking for a tool that does not exist, then using the right one, is one error in each arm.
        wrong, mem = "trusty-memory__memory_save", "trusty-memory__memory_note"
        no_such = f"<tool_use_error>Error: No such tool available: mcp__{wrong}</tool_use_error>"
        load, tcall = "mcp__tool-proxy__tool_load", "mcp__tool-proxy__tool_call"
        a, b = self.pair_w2(
            Cells.tool_turn(f"mcp__{wrong}", "t1", True, no_such) + Cells.tool_turn(MEMORY, "t2"),
            Cells.tool_turn(load, "t1", True) + Cells.tool_turn(load, "t2") + Cells.tool_turn(tcall, "t3"),
            [self.load(wrong, False), self.load(mem, True), self.call(mem)],
        )
        self.assertEqual((a["tool_choice_errors"], b["tool_choice_errors"]), (1, 1))
        self.assertEqual((a["success"], b["success"]), ("pass", "pass"))

    def test_refused_load_and_call_of_one_id_count_once_unreadable_load_not_measured(self) -> None:
        wrong, mem = "trusty-memory__memory_save", "trusty-memory__memory_note"
        no_such = f"<tool_use_error>Error: No such tool available: mcp__{wrong}</tool_use_error>"
        load, tcall = "mcp__tool-proxy__tool_load", "mcp__tool-proxy__tool_call"
        turns_b = Cells.tool_turn(load, "t1", True) + Cells.tool_turn(tcall, "t2", True)
        turns_b += Cells.tool_turn(load, "t3") + Cells.tool_turn(tcall, "t4")
        unknown_call = rec(method="tools/call", kind="call_through", tool="tool_call", id=wrong, is_error=True)
        a, b = self.pair_w2(
            Cells.tool_turn(f"mcp__{wrong}", "t1", True, no_such) + Cells.tool_turn(MEMORY, "t2"),
            turns_b,
            [self.load(wrong, False), unknown_call, self.load(mem, True), self.call(mem)],
        )
        self.assertEqual((a["tool_choice_errors"], b["tool_choice_errors"]), (1, 1))
        _, b = self.pair_w2([], [], [self.load(wrong, False, is_error=None), self.load(mem, True), self.call(mem)])
        self.assertEqual(b["tool_choice_errors"], "not measured")

    def test_w3_needs_search_evidence_and_accepts_path_forms(self) -> None:
        c = self.cells()
        self.c2(c, "c2w3a", Cells.tool_turn(MEMORY, "t1"), st.MARKER_FILE)  # right name, no search call
        r = self.rows(c)["c2w3a"]
        self.assertEqual(r["success"], "fail")
        c = self.cells()
        turns = Cells.tool_turn(MEMORY, "t1") + Cells.tool_turn(SEARCH, "t2")
        self.c2(c, "c2w3a", turns, f"`fixture/{st.MARKER_FILE}`")
        self.assertEqual(self.rows(c)["c2w3a"]["success"], "pass")

    def test_shell_use_in_a_tool_task_makes_the_cell_invalid(self) -> None:
        c = self.cells()
        turns = Cells.tool_turn(MEMORY, "t1") + Cells.tool_turn("Bash", "t2") + Cells.tool_turn(SEARCH, "t3")
        self.c2(c, "c2w3a", turns, st.MARKER_FILE)
        r = self.rows(c)["c2w3a"]
        self.assertEqual(r["status"], "invalid")
        self.assertEqual(r["bypass_check"], "BYPASS POSSIBLE: Bash")
        self.assertIn("possible tool bypass", r["reason"])

    def test_leaked_tool_list_makes_the_cell_invalid(self) -> None:
        c = self.cells()
        d = c.make("c2w1b", {"result": "391", "total_cost_usd": 0.1})
        c.claude_request(d, "r1", [{"role": "user", "content": "t"}], TOOLS_B + TOOLS_A)
        (d / "metrics/tool-proxy-c2w1b.jsonl").write_text(rec(method="initialize") + "\n")
        r = self.rows(c)["c2w1b"]
        self.assertEqual(r["status"], "invalid")
        self.assertEqual(r["first_request_tools_check"], "LEAK: 5 proxy tool(s), 3 server tool(s)")

    def test_first_request_pair_check_and_model_record(self) -> None:
        c = self.cells()
        self.c2(c, "c2w1a", [], "391")
        self.c2(c, "c2w1b", [], "391", [rec(method="initialize")])
        rows = self.rows(c)
        self.assertEqual(rows["c2w1a"]["first_request_pair_check"], "task text same; system text same")
        self.assertEqual(rows["c2w1a"]["model_requested"], "m")
        c = self.cells()
        self.c2(c, "c2w1a", [], "391")
        d = self.c2(c, "c2w1b", [], "391", [rec(method="initialize")])
        launch = json.loads((d / "out/launch.json").read_text())
        (d / "out/launch.json").write_text(json.dumps({**launch, "model": "other"}))
        body = json.loads((d / "capture/r1.request.json").read_text())
        body["messages"][0]["content"] = "another task\nRun id: c2w1b"
        (d / "capture/r1.request.json").write_text(json.dumps(body))
        rows = self.rows(c)
        check = rows["c2w1b"]["first_request_pair_check"]
        self.assertIn("MODEL DIFFERS", check)
        self.assertIn("task text DIFFERS", check)
        self.assertEqual(
            (rows["c2w1a"]["close"], rows["c2w1a"]["close_reason"]), ("not computed", "model differs between arms")
        )


class TmListedServersTests(unittest.TestCase):
    """#13697: Claude Code defers tm's servers and lists their tool names in a system message of the first request."""

    PLACEHOLDER = {"name": "DeferredToolPlaceholder", "defer_loading": True}
    BUILTIN = [{"name": n, "input_schema": {}} for n in ("Bash", "ToolSearch")]
    DEFERRED = [*BUILTIN, PLACEHOLDER]
    BARE = ["mcp__trusty-memory", "mcp__trusty-mpm", "mcp__trusty-search"]
    FULL = ["mcp__trusty-memory__memory_note", "mcp__trusty-mpm__agent_list", "mcp__trusty-search__grep"]

    def setUp(self) -> None:
        self.root = Path(tempfile.mkdtemp(prefix="ls-"))
        self.addCleanup(shutil.rmtree, self.root, True)

    def row(
        self, cell: str, tools: list, lines: list[str], blocks: bool = True, user: str = "t", system: str = "sys"
    ) -> dict:
        """The row of a one-request Claude Code cell whose system-role message holds `lines`."""
        c = Cells(self.root)
        shutil.rmtree(self.root / cell, True)
        d = c.make(cell, {"result": "391", "cost_usd": 0.1})
        text = "\n".join(["Synthetic list:", *lines, "End."])
        listing = {"role": "system", "content": [{"type": "text", "text": text}] if blocks else text}
        c.claude_request(d, "r1", [{"role": "user", "content": user}, listing], tools)
        path = d / "capture/r1.request.json"
        body = json.loads(path.read_text())
        path.write_text(json.dumps({**body, "system": [{"type": "text", "text": system}]}))
        if cell.endswith("b"):
            (d / f"metrics/tool-proxy-{cell}.jsonl").write_text(rec(method="initialize") + "\n")
        return {r["cell"]: r for r in collect.collect(self.root)}[cell]

    def test_tm_arm_a_with_all_three_servers_listed_is_ok(self) -> None:
        for blocks in (True, False):
            with self.subTest(blocks=blocks):
                r = self.row("tmw1a", self.DEFERRED, self.BARE + self.FULL, blocks)
                self.assertEqual(r["status"], "ok", r["reason"])
                self.assertTrue(r["first_request_tools_check"].startswith("ok: 0 proxy tool(s), 0 server tool(s)"))
                self.assertEqual(r["defer_loading_count"], 1)

    def test_tm_arm_a_names_each_server_that_is_not_listed(self) -> None:
        servers = ["trusty-memory", "trusty-mpm", "trusty-search"]
        for gone in (servers[:1], servers[1:2], servers[2:], servers[:2]):
            with self.subTest(gone):
                kept = [n for n in self.FULL if n.split("__")[1] not in gone]
                r = self.row("tmw1a", self.DEFERRED, self.BARE + kept)
                self.assertEqual(r["status"], "invalid")
                want = f"arm A servers not shown (no tool name listed in the first request for {', '.join(gone)})"
                self.assertIn(want, r["reason"])

    def test_tm_arm_a_counts_only_full_names_alone_on_a_line_of_a_system_message(self) -> None:
        prose = [f"Call {n} to do it." for n in self.FULL]
        alone = "\n".join(self.FULL)
        cases = {
            "bare names": {"lines": self.BARE + [f"{n}__" for n in self.BARE]},
            "wildcards": {"lines": [f"{n}__*" for n in self.BARE]},
            "prose": {"lines": prose},
            "top-level system": {"lines": [], "system": alone},
            "user text": {"lines": [], "user": alone},
        }
        for name, kw in cases.items():
            with self.subTest(name):
                r = self.row("tmw1a", self.DEFERRED, **kw)
                self.assertEqual(r["status"], "invalid")
                self.assertIn("for trusty-memory, trusty-mpm, trusty-search)", r["reason"])

    def test_tm_arm_a_needs_the_exact_deferred_placeholder(self) -> None:
        wrong = {
            "absent": [],
            "other name": [{"name": "DeferredToolPlaceholder2", "defer_loading": True}],
            "not deferred": [{"name": "DeferredToolPlaceholder"}],
        }
        for name, entry in wrong.items():
            with self.subTest(name):
                r = self.row("tmw1a", [*self.BUILTIN, *entry], self.FULL)
                self.assertEqual(r["status"], "invalid")
                self.assertIn("(no DeferredToolPlaceholder with defer_loading in the first request)", r["reason"])

    def test_tm_arm_a_proxy_tool_in_the_first_request_is_a_leak(self) -> None:
        r = self.row("tmw1a", [*self.DEFERRED, TOOLS_B[0]], self.FULL)
        self.assertEqual(r["status"], "invalid")
        self.assertEqual(r["first_request_tools_check"], "LEAK: 1 proxy tool(s), 0 server tool(s)")

    def test_tm_arm_a_with_loaded_server_schemas_needs_no_listing(self) -> None:
        r = self.row("tmw1a", [*self.BUILTIN, *TOOLS_A], [])
        self.assertEqual((r["status"], r["first_request_tools_check"]), ("ok", "ok: 0 proxy tool(s), 3 server tool(s)"))

    def test_tm_arm_b_with_a_listed_server_tool_is_a_leak_that_names_it(self) -> None:
        tools = [*self.DEFERRED, *TOOLS_B]
        for leaked in self.FULL:
            with self.subTest(leaked):
                r = self.row("tmw1b", tools, [*self.BARE, leaked])
                self.assertEqual(r["status"], "invalid")
                want = f"LEAK: 5 proxy tool(s), 0 server tool(s); 1 server tool name(s) listed: {leaked};"
                self.assertIn(want, r["reason"])
        many = [f"mcp__trusty-memory__t{i}" for i in range(5)]
        r = self.row("tmw1b", tools, many)
        self.assertIn(f"; 5 server tool name(s) listed: {', '.join(many[:3])}, ...;", r["reason"])

    def test_empty_or_unreadable_tm_capture_never_reads_as_a_server_verdict(self) -> None:
        for cell in ("tmw1a", "tmw1b"):
            for name, raw in (("empty", None), ("empty file", ""), ("cut JSON", '{"messages": [')):
                with self.subTest(f"{cell} {name}"):
                    self.row(cell, self.DEFERRED, self.FULL)
                    path = self.root / cell / "capture/r1.request.json"
                    path.unlink() if raw is None else path.write_text(raw)
                    r = {x["cell"]: x for x in collect.collect(self.root)}[cell]
                    self.assertIn("capture empty" if raw is None else "r1.request.json is not JSON", r["reason"])
                    for verdict in ("not shown", "LEAK", "listed", "trusty-", "mcp__"):
                        self.assertNotIn(verdict, r["reason"] + r["first_request_tools_check"])

    def test_tm_arm_b_with_only_bare_server_names_is_ok(self) -> None:
        r = self.row("tmw1b", [*self.DEFERRED, *TOOLS_B], self.BARE, system=f"Use {self.FULL[1]} for that.")
        self.assertEqual((r["status"], r["first_request_tools_check"]), ("ok", "ok: 5 proxy tool(s), 0 server tool(s)"))

    def test_c2_ignores_the_listing_in_both_arms(self) -> None:
        a = self.row("c2w1a", self.DEFERRED, self.FULL)
        self.assertEqual(a["status"], "invalid")
        self.assertEqual(a["first_request_tools_check"], "LEAK: 0 proxy tool(s), 0 server tool(s)")
        b = self.row("c2w1b", [*self.DEFERRED, *TOOLS_B], self.FULL)
        self.assertEqual((b["status"], b["first_request_tools_check"]), ("ok", "ok: 5 proxy tool(s), 0 server tool(s)"))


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

    def test_unmeasured_value_is_excluded_from_the_close_flag(self) -> None:
        rows = self.pair("not measured", 300.0)  # type: ignore[arg-type]
        self.assertEqual(rows[0]["close"], "not computed")
        self.assertIn("cost in arm b", rows[0]["close_reason"])
        rows = self.pair(3.0, 300.0, "not measured")
        self.assertEqual(
            (rows[1]["close"], rows[1]["close_reason"]), ("not computed", "not measured: success in arm b")
        )

    def test_incomplete_pair_is_not_computed(self) -> None:
        rows = self.pair(1.0, 100.0)
        rows[1]["status"] = "invalid"
        collect.flag_close(rows)
        self.assertEqual(rows[0]["close"], "not computed")


if __name__ == "__main__":
    unittest.main()
