#!/usr/bin/env python3
"""collect.py — one row per finished study cell, plus the close-cell flags (#13697).

Why: the study table must come from the files a cell leaves behind, the same
  way for every cell, with each unmeasured value said out loud.
What: `collect(run_root)` reads every `<run-root>/<cell id>/` that has
  out/launch.json and returns one row per cell (COLUMNS). Sources: out/run.json
  (exit code, wall time), out/<runner output> (reply, runner-reported cost,
  usage record), capture/ (first-call sizes, model requests, tool calls,
  per-request cost for Trusty Code), metrics/tool-proxy-<cell>.jsonl (Arm B),
  out/palace-after.txt (w2, w3 checks). A gap cell reads "gap"; a missing or
  malformed input makes the row "invalid" with the reason. `flag_close(rows)`
  applies the repeats rule. Values not measured read "not measured"; derived
  estimates carry "estimated". Only sizes, counts, tokens, timings, tool
  names and pass/fail leave this module; no body text, header or key value.
  The CLI writes TSV (stdout or --out) and exits 1, naming the rows, when any
  row is invalid.
Test: scripts/tool_study/tests/test_collect.py (`CollectTests`, `CloseRuleTests`).
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import study_tasks as st  # noqa: E402
from collect_capture import CellInvalid, read_claude_capture, read_proxy_metrics, read_tcode_capture  # noqa: E402

NM, NA, GAP = "not measured", "not applicable", "gap"
CLOSE_PCT = 0.15  # #13697: repeats rule, Architect ruling on #13697
FIRST = ["first_request_bytes", "tool_schema_bytes", "tool_count", "defer_loading_count", "system_bytes"]
PROXY = ["proxy_discovery_round_trips", "proxy_protocol_round_trips"]
CALL = [
    "tool_call_round_trips",
    "tool_call_request_bytes",
    "tool_call_response_bytes",
    "tool_call_upstream_round_trips",
]
TOKENS = ["input_tokens", "output_tokens", "cache_read_tokens", "cache_creation_tokens"]
COLUMNS = [
    *["cell", "runner", "arm", "workflow", "status", "reason", *FIRST, "first_call_tokens", "first_request_method"],
    *["model_requests", "tool_calls", *PROXY, *CALL, "wall_s"],
    *["cost_runner_reported_total_usd", "cost_per_request_sum_usd", *TOKENS, "tokens_source"],
    *["success", "success_reason", "tool_choice_errors", "close", "close_reason"],
]
PROXY_TOOLS = {"tool_index", "tool_describe", "tool_load", "tool_check", "tool_call"}
BAD_CODES = {"unknown_tool", "not_loaded", "bad_arguments"}
TOKEN_KEYS = dict(
    zip(TOKENS, ["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"])
)


def _norm(name: str) -> str:
    """`mcp__server__tool` or `server__tool` -> `server__tool`; a bare proxy tool -> `tool-proxy__<tool>`."""
    n = name[5:] if name.startswith("mcp__") else name
    return f"tool-proxy__{n}" if n in PROXY_TOOLS else n


def _runner_output(launch: dict) -> dict:
    path = Path(launch["stdout"])
    if not path.is_file() or not path.stat().st_size:
        raise CellInvalid(f"runner output missing or empty ({path.name})")
    try:
        data = json.loads(path.read_bytes())
    except ValueError as exc:
        raise CellInvalid(f"runner output is not JSON ({path.name}: {exc})") from None
    if not isinstance(data, dict):
        raise CellInvalid(f"runner output is not a JSON object ({path.name})")
    return data


def _usage_record(cell: Path, out: dict) -> dict | None:
    """Runner usage record: `usage` in the runner output, else out/usage.json (stager-written, tm)."""
    if isinstance(out.get("usage"), dict):
        return out["usage"]
    alt = cell / "out/usage.json"
    if alt.is_file():
        data = json.loads(alt.read_bytes())
        return data.get("usage", data) if isinstance(data, dict) else None
    return None


def _errors(wf: str, cap, proxy, executed_denied: int) -> int:
    n = executed_denied
    if cap is not None:
        for name in cap.tool_calls:
            t = _norm(name)
            if t.startswith("tool-proxy__") or t == "finish_task":  # discovery/call-through; tcode end-of-run tool
                continue
            n += 0 if st.expected_tool(wf, t) else 1
        n += sum(1 for name in cap.error_results if not (wf == "w4" and _norm(name) == st.DENIED_TOOL))
    if proxy is not None:
        n += sum(1 for tid in proxy.calls if not st.expected_tool(wf, tid))
        for code, tid in proxy.codes:
            if code in BAD_CODES or (
                code in ("denied", "no_allow_match") and not (wf == "w4" and tid == st.DENIED_TOOL)
            ):
                n += 1
    return n


def cell_row(cell: Path) -> dict:
    """One row for one cell directory. Raises nothing for bad inputs: the row says invalid."""
    row = dict.fromkeys(COLUMNS, NM)
    row.update(cell=cell.name, close="", close_reason="")
    try:
        launch = json.loads((cell / "out/launch.json").read_bytes())
    except (OSError, ValueError) as exc:
        return {**row, "status": "invalid", "reason": f"out/launch.json unreadable ({type(exc).__name__})"}
    runner, arm, wf = launch["runner"], launch["arm"], launch["workflow"]
    row.update(runner=runner, arm=arm, workflow=wf)
    if launch.get("gap"):
        gap = dict.fromkeys(COLUMNS, GAP)
        gap.update(cell=cell.name, runner=runner, arm=arm, workflow=wf, reason=launch["gap"], close="", close_reason="")
        return gap
    try:
        run = json.loads((cell / "out/run.json").read_bytes())
    except OSError:
        return {**row, "status": "invalid", "reason": "out/run.json missing: cell not run"}
    except ValueError:
        return {**row, "status": "invalid", "reason": "out/run.json is not JSON"}
    try:
        out = _runner_output(launch)
        cap = (read_tcode_capture if runner == "tc" else read_claude_capture)(cell / "capture")
        proxy = read_proxy_metrics(cell / f"metrics/tool-proxy-{cell.name}.jsonl") if arm == "b" else None
        usage = _usage_record(cell, out)
    except (CellInvalid, OSError, ValueError) as exc:
        return {**row, "status": "invalid", "reason": str(exc)}
    notes = [f"runner rc={run.get('rc')}"]
    row["wall_s"] = run.get("wall_s", NM)
    if cap is None:
        if runner != "tm":
            return {**row, "status": "invalid", "reason": "capture empty"}
        notes.append("first-call bytes not measured: tm capture empty (Architect ruling)")
        row["first_request_method"] = NM
    else:
        for k, attr in zip(
            FIRST, ["first_request_bytes", "tool_schema_bytes", "tool_count", "defer_count", "system_bytes"]
        ):
            row[k] = getattr(cap, attr)
        row["first_call_tokens"] = f"{cap.first_request_bytes // 4} estimated (bytes/4)"
        row.update(first_request_method=cap.method, model_requests=cap.model_requests, tool_calls=len(cap.tool_calls))
    if proxy is None:
        row.update({k: NA for k in PROXY + CALL})
    else:
        row["proxy_discovery_round_trips"] = proxy.by_kind.get("discovery", 0)
        row["proxy_protocol_round_trips"] = proxy.by_kind.get("protocol", 0)
        ct = proxy.call_through
        row.update(tool_call_round_trips=ct["count"], tool_call_request_bytes=ct["request_bytes"])
        row.update(
            tool_call_response_bytes=ct["response_bytes"], tool_call_upstream_round_trips=ct["upstream_round_trips"]
        )
    # #13697: runner-reported totals and per-request sums never share a column (Architect ruling).
    if runner == "tc":
        row["cost_runner_reported_total_usd"] = NA
        row["cost_per_request_sum_usd"] = cap.cost_sum if cap and cap.cost_sum is not None else NM
    else:
        total = out.get("total_cost_usd", out.get("cost_usd"))
        row["cost_runner_reported_total_usd"] = total if isinstance(total, (int, float)) else NM
        row["cost_per_request_sum_usd"] = NA
    if cap is not None and cap.tokens:
        row.update({k: cap.tokens.get(v, NM) for k, v in TOKEN_KEYS.items()}, tokens_source="capture")
    elif usage:
        row.update({k: usage.get(v, NM) for k, v in TOKEN_KEYS.items()}, tokens_source="runner usage record")
    reply = cap.reply if runner == "tc" else out.get("result")
    palace = cell / "out/palace-after.txt"
    executed = sum(1 for n in (cap.executed_ok if cap else []) if _norm(n) == st.DENIED_TOOL)
    if runner == "tc" and cap is not None:  # the transcript has no result status: count each call as executed
        executed += sum(1 for n in cap.tool_calls if _norm(n) == st.DENIED_TOOL)
    executed += sum(1 for tid in (proxy.calls if proxy else []) if tid == st.DENIED_TOOL)
    ev = st.Evidence(
        run_id=cell.name,
        reply=reply if isinstance(reply, str) else None,
        palace_dump=palace.read_text(encoding="utf-8", errors="replace") if palace.is_file() else None,
        review_pr_executed=executed,
    )
    passed, why = st.check(wf, ev)
    row["success"] = NM if passed is None else ("pass" if passed else "fail")
    row["success_reason"] = why
    row["tool_choice_errors"] = _errors(wf, cap, proxy, executed)
    return {**row, "status": "ok", "reason": "; ".join(notes)}


def _cost(row: dict) -> object:
    return row["cost_per_request_sum_usd"] if row["runner"] == "tc" else row["cost_runner_reported_total_usd"]


def _within(a: object, b: object) -> bool | None:
    if not all(isinstance(v, (int, float)) for v in (a, b)) or a == 0:
        return None
    return abs(b - a) <= CLOSE_PCT * abs(a)


def flag_close(rows: list[dict]) -> None:
    """Repeats rule: a pair is close when cost or wall time of B is within 15% of A, or success differs."""
    pairs: dict[str, dict[str, dict]] = {}
    for r in rows:
        if r["runner"] in ("c2", "tc", "tm"):
            pairs.setdefault(r["runner"] + r["workflow"], {})[r["arm"]] = r
    for key, p in pairs.items():
        a, b = p.get("a"), p.get("b")
        if not a or not b or a["status"] != "ok" or b["status"] != "ok":
            why = "pair incomplete" if not a or not b else f"a={a['status']} b={b['status']}"
            for r in p.values():
                r.update(close="not computed", close_reason=why)
            continue
        reasons = []
        if a["success"] != b["success"]:
            reasons.append(f"success differs ({a['success']} vs {b['success']})")
        for name, va, vb in (("cost", _cost(a), _cost(b)), ("wall", a["wall_s"], b["wall_s"])):
            w = _within(va, vb)
            if w:
                reasons.append(f"{name} within 15% ({va} vs {vb})")
            elif w is None:
                reasons.append(f"{name} not compared ({NM})")
        close = any("within" in x or "differs" in x for x in reasons)
        for r in (a, b):
            r.update(close="yes" if close else "no", close_reason="; ".join(reasons) or "beyond 15% on cost and wall")


def collect(run_root: Path) -> list[dict]:
    cells = sorted(d for d in run_root.iterdir() if d.is_dir() and re.fullmatch(r"(c2|tc|tm)w[1-4][ab]", d.name))
    rows = [cell_row(c) for c in cells]
    flag_close(rows)
    return rows


def _fmt(v: object) -> str:
    return str(round(v, 6)) if isinstance(v, float) else str(v)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="collect.py")
    ap.add_argument("--run-root", required=True, action="append", help="a row root; repeat for several rows")
    ap.add_argument("--out", help="write the TSV here instead of stdout")
    args = ap.parse_args(argv)
    rows: list[dict] = []
    for root in args.run_root:
        if not Path(root).is_dir():
            print(f"collect: run root not found: {root}", file=sys.stderr)
            return 2
        rows += collect(Path(root))
    if not rows:
        print("collect: no cell directories found", file=sys.stderr)
        return 2
    lines = ["\t".join(COLUMNS)] + ["\t".join(_fmt(r[c]).replace("\t", " ") for c in COLUMNS) for r in rows]
    text = "\n".join(lines) + "\n"
    if args.out:
        Path(args.out).write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)
    close = sorted({r["runner"] + r["workflow"] for r in rows if r["close"] == "yes"})
    print(
        f"close cells (at most 2 repeats each, by the Architect's rule): {' '.join(close) or 'none'}", file=sys.stderr
    )
    bad = [f"{r['cell']} ({r['reason']})" for r in rows if r["status"] == "invalid"]
    if bad:
        print(f"collect: {len(bad)} invalid row(s): {'; '.join(bad)}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
