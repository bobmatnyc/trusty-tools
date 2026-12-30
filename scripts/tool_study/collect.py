#!/usr/bin/env python3
"""collect.py — one row per finished study cell, plus the pair checks and close flags (#13697).

Why: the study table must come from the files a cell leaves behind, the same
  way for every cell, with each unmeasured value said out loud.
What: `collect(run_root)` reads every `<run-root>/<cell id>/` that has
  out/launch.json and returns one row per cell (COLUMNS). Sources: out/run.json
  (exit code, wall time), out/<runner output> (reply, runner-reported cost,
  usage record), capture/ (first-call sizes, first-request model and hashes,
  tool calls with their result status, per-request cost for Trusty Code),
  metrics/tool-proxy-<cell>.jsonl (Arm B), out/palace-after.txt (w2, w3).
  Tool-choice errors and the success evidence come from tool_errors.py. A gap
  cell reads "gap"; a missing or malformed input, a leaked tool list, tm Arm A
  servers not shown or a possible tool bypass makes the row "invalid" with the
  reason. `pair_check` compares the two arms' first requests and models; `flag_close` applies the
  repeats rule to pairs whose inputs were all measured. A value not measured
  reads "not measured"; derived estimates carry "estimated". Only sizes,
  counts, hashes, tokens, timings, tool names and pass/fail leave this module.
  The CLI writes TSV (stdout or --out) and exits 1, naming the rows, when any
  row is invalid.
Test: scripts/tool_study/tests/test_collect.py (`CollectTests`, `ToolChoiceErrorTests`,
  `TmListedServersTests`, `CloseRuleTests`).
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
import tool_errors as te  # noqa: E402
from collect_capture import (  # noqa: E402
    DEFER_PLACEHOLDER,
    Capture,
    CellInvalid,
    read_claude_capture,
    read_proxy_metrics,
    read_tcode_capture,
)

NM, NA, GAP = "not measured", "not applicable", "gap"
CLOSE_PCT = 0.15  # #13697: repeats rule, Architect ruling on #13697
SERVERS = ("trusty-memory", "trusty-mpm", "trusty-search", "trusty-review")
TM_SERVERS = SERVERS[:3]  # the servers tm adds itself; trusty-review is opt-in there
FIRST = ["first_request_bytes", "tool_schema_bytes", "tool_count", "defer_loading_count", "system_bytes"]
FIRST_REQ = ["model_first_request", "first_request_system_sha", "first_request_task_sha"]
PROXY = ["proxy_discovery_round_trips", "proxy_protocol_round_trips", "proxy_not_loaded"]
CALL = [
    "tool_call_round_trips",
    "tool_call_request_bytes",
    "tool_call_response_bytes",
    "tool_call_upstream_round_trips",
]
TOKENS = ["input_tokens", "output_tokens", "cache_read_tokens", "cache_creation_tokens"]
COLUMNS = [
    *["cell", "runner", "arm", "workflow", "status", "reason", *FIRST, "first_call_tokens", "first_request_method"],
    *["model_requested", *FIRST_REQ, "first_request_tools_check", "first_request_pair_check"],
    *["model_requests", "tool_calls", *PROXY, *CALL, "wall_s"],
    *["cost_runner_reported_total_usd", "cost_per_request_sum_usd", *TOKENS, "tokens_source"],
    *["success", "success_reason", "tool_choice_errors", "denied_tool_reached_server", "bypass_check"],
    *["close", "close_reason"],
]
TOKEN_KEYS = dict(
    zip(TOKENS, ["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"])
)


def _nm(v: object) -> object:
    return NM if v is None else v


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
    """Runner usage record: `usage` in the runner output, else out/usage.json, which only a stager can write.

    `tm prompt --json` prints no token count (#13697: PromptResult, crates/trusty-mpm/src/bin/tm/commands/prompt_run.rs).
    """
    if isinstance(out.get("usage"), dict):
        return out["usage"]
    alt = cell / "out/usage.json"
    if alt.is_file():
        data = json.loads(alt.read_bytes())
        return data.get("usage", data) if isinstance(data, dict) else None
    return None


def _tm_deferred_check(listed: dict[str, list[str]], placeholder: bool) -> tuple[bool, str]:
    """tm Arm A, no proxy or server tool in `tools`: needs the placeholder and a listed tool of each server."""
    missing = [] if placeholder else [f"no {DEFER_PLACEHOLDER} with defer_loading in the first request"]
    if unlisted := [srv for srv, names in listed.items() if not names]:
        missing.append(f"no tool name listed in the first request for {', '.join(unlisted)}")
    if missing:
        return False, f"arm A servers not shown ({'; '.join(missing)})"
    counts = ", ".join(f"{len(names)} {srv}" for srv, names in listed.items())
    return True, f"ok: 0 proxy tool(s), 0 server tool(s); deferred, listed by name: {counts}"


def tools_check(runner: str, arm: str, cap: Capture) -> tuple[bool, str]:
    """First-request tool list: Arm B holds the 5 proxy tools and no server tool; Arm A a server tool and no proxy tool.

    #13697: Claude Code defers tm's servers and lists their tools by name. tm Arm A may show its servers that way
    (`_tm_deferred_check`); tm Arm B must list none of them.
    """
    t = [te.norm(n) for n in cap.first.tool_names]
    proxy = sum(1 for n in t if n.startswith("tool-proxy__"))
    server = sum(1 for n in t if n.partition("__")[0] in SERVERS)
    ok = (proxy, server == 0) == (5, True) if arm == "b" else proxy == 0 and server > 0
    text = f"{proxy} proxy tool(s), {server} server tool(s)"
    if runner == "tm":
        listed = {srv: sorted(n for n in cap.listed_tools if n.startswith(f"mcp__{srv}__")) for srv in TM_SERVERS}
        if arm == "a" and (proxy, server) == (0, 0):
            return _tm_deferred_check(listed, cap.placeholder)
        if arm == "b" and (leaked := [n for names in listed.values() for n in names]):
            ok = False
            text += f"; {len(leaked)} server tool name(s) listed: {', '.join(leaked[:3])}{', ...' * (len(leaked) > 3)}"
    return ok, f"{'ok' if ok else 'LEAK'}: {text}"


def cell_row(cell: Path) -> dict:
    """One row for one cell directory. Raises nothing for bad inputs: the row says invalid."""
    row = dict.fromkeys(COLUMNS, NM)
    row.update(cell=cell.name, close="", close_reason="")
    try:
        launch = json.loads((cell / "out/launch.json").read_bytes())
    except (OSError, ValueError) as exc:
        return {**row, "status": "invalid", "reason": f"out/launch.json unreadable ({type(exc).__name__})"}
    runner, arm, wf = launch["runner"], launch["arm"], launch["workflow"]
    row.update(runner=runner, arm=arm, workflow=wf, model_requested=launch.get("model", NM))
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
        cap = (read_tcode_capture if runner == "tc" else read_claude_capture)(cell / "capture", cell.name)
        proxy = read_proxy_metrics(cell / f"metrics/tool-proxy-{cell.name}.jsonl") if arm == "b" else None
        usage = _usage_record(cell, out)
    except (CellInvalid, OSError, ValueError) as exc:
        return {**row, "status": "invalid", "reason": str(exc)}
    notes, invalid = [f"runner rc={run.get('rc')}"], []
    row["wall_s"] = run.get("wall_s", NM)
    if type(run.get("key_prefix_after")) is not int:  # #13697: a run without its leak check is not a clean cell
        invalid.append(f"after key scan not recorded ({run.get('after_scan', 'no status')})")
    if cap is None:
        if runner != "tm":
            return {**row, "status": "invalid", "reason": "capture empty"}
        notes.append("capture empty (tm, Architect ruling): first request, tool calls and errors not measured")
        row["first_request_method"] = NM
    else:
        for k, attr in zip(
            FIRST, ["first_request_bytes", "tool_schema_bytes", "tool_count", "defer_count", "system_bytes"]
        ):
            row[k] = getattr(cap, attr)
        row["first_call_tokens"] = f"{cap.first_request_bytes // 4} estimated (bytes/4)"
        row.update(first_request_method=cap.method, model_requests=cap.model_requests, tool_calls=len(cap.calls))
        f = cap.first
        row.update(
            model_first_request=f.model, first_request_system_sha=f.system_sha, first_request_task_sha=f.task_sha
        )
        ok, row["first_request_tools_check"] = tools_check(runner, arm, cap)
        if not ok:
            why = row["first_request_tools_check"]
            invalid.append(f"first-request tool list {why}" if why.startswith("LEAK") else why)
    if proxy is None:
        row.update({k: NA for k in PROXY + CALL})
    else:
        row["proxy_discovery_round_trips"] = proxy.by_kind.get("discovery", 0)
        row["proxy_protocol_round_trips"] = proxy.by_kind.get("protocol", 0)
        row["proxy_not_loaded"] = sum(1 for r in proxy.records if r.get("code") == "not_loaded")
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
    else:
        why = (cap.tokens_gap or "no token count in any response") if cap else "capture empty"
        notes.append(f"tokens {NM}: no usage in the runner output; {why}")
    reply = cap.reply if runner == "tc" and cap else out.get("result")
    palace = cell / "out/palace-after.txt"
    s = te.summary(wf, cap, proxy)
    ev = st.Evidence(
        run_id=cell.name,
        reply=reply if isinstance(reply, str) else None,
        palace_dump=palace.read_text(encoding="utf-8", errors="replace") if palace.is_file() else None,
        review_pr_reached=s["denied_tool_reached_server"],
        memory_write_ok=s["memory_write_ok"],
        search_ok=s["search_ok"],
    )
    passed, why = st.check(wf, ev)
    row["success"] = NM if passed is None else ("pass" if passed else "fail")
    row["success_reason"] = why
    row["tool_choice_errors"] = _nm(s["tool_choice_errors"])
    row["denied_tool_reached_server"] = _nm(s["denied_tool_reached_server"])
    # #13697: a shell or file tool can reach the fixture and the server CLIs; a tool task that used one is invalid.
    if wf == "w1":
        row["bypass_check"] = f"{NA}: w1 needs no tool"
    elif s["bypass_tools"] is None:
        row["bypass_check"] = f"{NM}: capture empty"
    elif s["bypass_tools"]:
        row["bypass_check"] = f"BYPASS POSSIBLE: {', '.join(s['bypass_tools'])}"
        invalid.append(f"possible tool bypass ({', '.join(s['bypass_tools'])})")
    else:
        row["bypass_check"] = "no shell, file or web tool used"
    if invalid:
        return {**row, "status": "invalid", "reason": "; ".join(invalid + notes)}
    return {**row, "status": "ok", "reason": "; ".join(notes)}


def _pairs(rows: list[dict]) -> dict[str, dict[str, dict]]:
    pairs: dict[str, dict[str, dict]] = {}
    for r in rows:
        if r["runner"] in ("c2", "tc", "tm"):
            pairs.setdefault(r["runner"] + r["workflow"], {})[r["arm"]] = r
    return pairs


def pair_check(rows: list[dict]) -> None:
    """First-request check per pair: same task text, system text and model in both arms, or say why not."""
    for p in _pairs(rows).values():
        a, b = p.get("a"), p.get("b")
        if not a or not b or GAP in (a["status"], b["status"]):
            for r in p.values():
                r["first_request_pair_check"] = "not computed: pair incomplete or a gap"
            continue
        parts = []
        if a["model_requested"] != b["model_requested"]:
            parts.append(f"MODEL DIFFERS (requested {a['model_requested']} vs {b['model_requested']})")
        missing = [x["arm"] for x in (a, b) if x["first_request_task_sha"] == NM]
        if missing:
            parts.append(f"{NM}: capture empty in arm {', '.join(missing)}")
        else:
            if a["model_first_request"] != b["model_first_request"]:
                parts.append(f"MODEL DIFFERS (first request {a['model_first_request']} vs {b['model_first_request']})")
            for what in ("task", "system"):
                k = f"first_request_{what}_sha"
                parts.append(f"{what} text {'same' if a[k] == b[k] else 'DIFFERS'}")
        for r in (a, b):
            r["first_request_pair_check"] = "; ".join(parts)


def _within(a: float, b: float) -> bool | None:
    return None if a == 0 else abs(b - a) <= CLOSE_PCT * abs(a)


def _cost(row: dict) -> object:
    return row["cost_per_request_sum_usd"] if row["runner"] == "tc" else row["cost_runner_reported_total_usd"]


def flag_close(rows: list[dict]) -> None:
    """Repeats rule: a pair is close when cost or wall time of B is within 15% of A, or success differs.

    A pair with an unmeasured success, cost or wall time, or a model difference, is "not computed"
    with the reason: no "not measured" value enters the comparison.
    """
    for p in _pairs(rows).values():
        a, b = p.get("a"), p.get("b")
        if not a or not b or a["status"] != "ok" or b["status"] != "ok":
            why = "pair incomplete" if not a or not b else f"a={a['status']} b={b['status']}"
            for r in p.values():
                r.update(close="not computed", close_reason=why)
            continue
        inputs = {"success": (a["success"], b["success"]), "cost": (_cost(a), _cost(b))}
        inputs["wall"] = (a["wall_s"], b["wall_s"])
        unmeasured = [
            f"{name} in arm {arm}"
            for name, vals in inputs.items()
            for arm, v in zip("ab", vals)
            if not (v in ("pass", "fail") if name == "success" else isinstance(v, (int, float)))
        ]
        if unmeasured or "MODEL DIFFERS" in str(a.get("first_request_pair_check")):
            why = f"{NM}: {', '.join(unmeasured)}" if unmeasured else "model differs between arms"
            for r in (a, b):
                r.update(close="not computed", close_reason=why)
            continue
        reasons = []
        if a["success"] != b["success"]:
            reasons.append(f"success differs ({a['success']} vs {b['success']})")
        for name in ("cost", "wall"):
            va, vb = inputs[name]
            w = _within(va, vb)
            if w:
                reasons.append(f"{name} within 15% ({va} vs {vb})")
            elif w is None:
                reasons.append(f"{name} not compared (arm a is 0)")
        close = any("within" in x or "differs" in x for x in reasons)
        for r in (a, b):
            r.update(close="yes" if close else "no", close_reason="; ".join(reasons) or "beyond 15% on cost and wall")


def collect(run_root: Path) -> list[dict]:
    cells = sorted(d for d in run_root.iterdir() if d.is_dir() and re.fullmatch(r"(c2|tc|tm)w[1-4][ab]", d.name))
    rows = [cell_row(c) for c in cells]
    pair_check(rows)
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
