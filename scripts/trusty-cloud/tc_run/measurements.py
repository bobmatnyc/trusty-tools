"""`measurements.json` schema 1: the figures metrics.json has no field for (#14140).

Why: `metrics.json` stays exactly schema 1 so `RunResult` parses it
unchanged; the sizing and proof figures go to
a sibling file in the run dir.
What: `build` reports the container's peak memory and CPU, CPU throttling
(cgroup `cpu.stat`), per-call model latency (from `LlmResponded`), wall time
per phase (start: run start to checkout done; model: the sum of task
durations; test: the separate test step), and the tree ids (pinned, checked
out, patched, tested). #14140: `upstream` (bedrock, fake, none) names a
rehearsal as a fake, and `cleanup` says whether the containers are proven
gone (clean, leftovers, unproven). #14192: `records` says whether the figures are proven complete. A value not measured is `"unknown"`.
`validate` refuses `null`, `""` and a wrong key set.
Test: `tests.test_metrics.MeasurementsTest`,
`tests.test_flow.FlowTest.test_full_rehearsal_flow`.
"""
# #14140: measurements.json.

from __future__ import annotations

from typing import Any

from .metrics import UNKNOWN, _walk, calls_known, fig, records_state, total
from .rundir import ms_between, now_iso

SCHEMA_VERSION = 1
KEYS = {
    "schema_version", "updated_at", "run_id", "container", "model_calls", "model_latency",
    "phases_ms", "tree", "test_step", "upstream", "cleanup", "records",
}


def _calls(events: list[dict[str, Any]]) -> list[dict[str, Any]]:
    out = []
    for env in events:
        if env.get("kind") != "llm_responded":
            continue
        ev = env.get("event") or {}
        out.append({"at": env.get("at") or UNKNOWN, "call_id": ev.get("call_id") or UNKNOWN,
                    "role": ev.get("role") if ev.get("role") in ("pm", "coder") else UNKNOWN,
                    "model": ev.get("model") or UNKNOWN, "latency_ms": fig(ev.get("latency_ms")),
                    "result": ev.get("result") or UNKNOWN})
    return out


def _latency(calls: list[dict[str, Any]], known: bool) -> dict[str, Any]:
    vals = sorted(c["latency_ms"] for c in calls if isinstance(c["latency_ms"], int))
    if not vals:
        return {"calls": len(calls) if known else UNKNOWN, "p50_ms": UNKNOWN,
                "max_ms": UNKNOWN, "sum_ms": UNKNOWN}
    return {"calls": len(calls), "p50_ms": vals[len(vals) // 2], "max_ms": vals[-1], "sum_ms": sum(vals)}


def build(state: dict[str, Any], events: list[dict[str, Any]], updated_at: str | None = None) -> dict[str, Any]:
    """The full `measurements.json` document."""
    stats = state.get("stats") or {}
    tr = state.get("test_run") or {}
    patch = state.get("patch") or {}
    tasks = state.get("tasks") or []
    times = state["times"]
    known = calls_known(state, events)
    calls = _calls(events) if known else []
    tested, coded = tr.get("tested_tree"), patch.get("tree")
    return {
        "schema_version": SCHEMA_VERSION,
        "updated_at": updated_at or now_iso(),
        "run_id": state["run_id"],
        "container": {
            "limit_cpus": fig(state.get("cpus")), "limit_memory": fig(state.get("memory")),
            "samples": stats.get("samples", 0),
            "peak_cpu_pct": fig(stats.get("peak_cpu_pct")),
            "peak_mem_bytes": fig(stats.get("peak_mem_bytes")),
            "cgroup_memory_peak_bytes": fig(stats.get("memory_peak")),
            "mem_limit_bytes": fig(stats.get("mem_limit_bytes")),
            "nr_periods": fig(stats.get("nr_periods")),
            "nr_throttled": fig(stats.get("nr_throttled")),
            "throttled_usec": fig(stats.get("throttled_usec")),
        },
        "model_calls": calls if known else UNKNOWN,
        "model_latency": _latency(calls, known),
        "phases_ms": {
            "start": fig(ms_between(times["started"], times.get("checkout_done"))),
            "model": total([ms_between(t.get("started"), t.get("ended")) for t in tasks]) if tasks else UNKNOWN,
            "test": fig(ms_between(tr.get("started"), tr.get("ended"))),
        },
        "tree": {
            "pinned": fig(state.get("base_tree")), "checkout": fig(state.get("checkout_tree")),
            "patched": fig(coded), "tested": fig(tested),
            "tested_matches_patched": UNKNOWN if not (tested and coded) else tested == coded,
        },
        "records": records_state(state),
        "upstream": fig(state.get("upstream")),
        "cleanup": {k: fig((state.get("cleanup") or {}).get(k)) for k in ("result", "by", "detail", "at")},
        "test_step": {"where": fig(tr.get("where")), "command": fig(tr.get("command")),
                      "exit_code": fig(tr.get("exit_code")), "started": fig(tr.get("started")),
                      "ended": fig(tr.get("ended"))},
    }


def validate(doc: dict[str, Any]) -> list[str]:
    """Every way `doc` breaks the measurements rules; empty when valid."""
    problems: list[str] = []
    if set(doc) != KEYS:
        problems.append(f"key set differs: {sorted(set(doc) ^ KEYS)}")
    if doc.get("schema_version") != SCHEMA_VERSION:
        problems.append("schema_version must be 1")
    _walk(doc, "", problems)
    return problems
