"""`metrics.json` schema 1, built from run state, events and transcript (#14140).

Why: `docs/reference/tc-run-result-format.md` is the contract the Cloud
Sessions page reads, and `trusty_code::run_result::RunResult` parses it.
What: `build` turns `run.json` (where `None` means not measured), the event
envelopes and the `session.get_transcript` record into the document; `None`
becomes the string `"unknown"`, never `0` or `null`. (#14193) A run with a signer takes its cost from the signer's log. (#14139) A transcript
flagged `tokens_unknown` or with `uncertain_calls` makes the token and USD
totals unknown, and a cache count of 0 is unknown. `validate` checks a
document against the doc's rules and the reference key set, and `write`
refuses to write a document that fails it.
The file is exactly schema 1, no extra key, so `RunResult` parses it. The
figures schema 1 has no field for go to the sibling `measurements.json`
(`tc_run.measurements`); `write` replaces both together.
Test: `tests.test_metrics`.
"""
# #14140: metrics.json writer and validator.

from __future__ import annotations

from typing import Any

from . import signer_cost
from .rundir import RunDir, dump_json, ms_between, now_iso, write_atomic

UNKNOWN = "unknown"
SCHEMA_VERSION = 1
# #14139: the number of tasks a saved transcript.json covers (`ops.fetch_transcript` writes it).
TASKS_COVERED = "tc_tasks_covered"

# The key tree of the doc's example; `tests.test_metrics` checks it against
# the example in docs/reference/tc-run-result-format.md.
ROLE_KEYS = ["turns", "input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens"]
CALL_KEYS = ["role", "model", "signer_model", "input_tokens", "output_tokens",
             "cache_read_tokens", "cache_write_tokens", "latency_ms", "result"]
TASK_KEYS = ["started", "ended", "duration_ms", "status"]
REFERENCE_KEYS: dict[str, Any] = {
    "schema_version": None, "updated_at": None,
    "run": {"run_id": None, "session_id": None, "repo": None, "sha": None, "task": None,
            "mode": None, "work_status": None, "accepted": None,
            "node": {"provider": None, "instance_type": None, "region": None, "status": None}},
    "times": {"started": None, "checkout_done": None, "first_response": None,
              "ended": None, "duration_ms": None, "tasks": None},
    "models": {"pm": None, "coder": None},
    "usage": {"pm": dict.fromkeys(ROLE_KEYS), "coder": dict.fromkeys(ROLE_KEYS)},
    "calls": None,
    "cost": dict.fromkeys(["pm_usd", "coder_usd", "model_usd", "compute_usd", "known_usd",
                           "total_usd", "budget_usd", "budget_left_usd", "cost_basis",
                           "is_worst_case", "is_final"]),
    "test": {"command": None, "exit_code": None},
    "teardown": {"result": None, "leftover": None},
    "reconciliation": dict.fromkeys(["signer_tokens", "transcript_tokens", "signer_usd",
                                     "transcript_usd", "mismatch"]),
}

WORK_STATUSES = {"queued", "running", "done", "failed", "cancelled"}
NODE_STATUSES = {"provisioning", "active", "decommissioning", "decommissioned", "failed"}
SESSION_TO_WORK = {"finished": "done", "cancelled": "cancelled", "failed": "failed",
                   "deadline_exceeded": "failed", "turn_cap_exceeded": "failed"}


def fig(value: Any) -> Any:
    """`None` -> `"unknown"`; any measured value unchanged."""
    return UNKNOWN if value is None else value


def total(parts: list[Any]) -> Any:
    """The sum, or `"unknown"` when any part is unknown."""
    if any(p is None or p == UNKNOWN for p in parts):
        return UNKNOWN
    return round(sum(parts), 6) if any(isinstance(p, float) for p in parts) else sum(parts)


def known_part(parts: list[Any]) -> float:
    """The sum of the measured parts only: a lower bound."""
    return round(sum(p for p in parts if isinstance(p, (int, float)) and not isinstance(p, bool)), 6)


def work_status(state: dict[str, Any]) -> str:
    """`run.work_status` from the task list."""
    tasks = state.get("tasks") or []
    if state.get("work"):                   # #14479: the change was lost, whatever its tasks say
        return "failed"
    if not tasks:
        return "failed" if state.get("node_status") == "failed" else "queued"
    if any(t.get("status") == "running" for t in tasks):
        return "running"
    return tasks[-1].get("status") or "failed"


def _call(env: dict[str, Any]) -> dict[str, Any]:
    ev = env.get("event") or {}
    tokens = {k: ev.get(src, UNKNOWN) for k, src in (
        ("input_tokens", "prompt_tokens"), ("output_tokens", "completion_tokens"),
        ("cache_read_tokens", "cache_read_tokens"), ("cache_write_tokens", "cache_write_tokens"))}
    if tokens["input_tokens"] == 0 and tokens["output_tokens"] == 0:
        tokens = dict.fromkeys(tokens, UNKNOWN)  # the doc's 0/0 rule
    for key in ("cache_read_tokens", "cache_write_tokens"):
        if tokens[key] == 0:
            tokens[key] = UNKNOWN  # #14139: the shared usage type stores a missing cache count as 0
    role = ev.get("role")
    return {"role": role if role in ("pm", "coder") else UNKNOWN,
            "model": ev.get("model") or UNKNOWN, "signer_model": UNKNOWN, **tokens,
            "latency_ms": fig(ev.get("latency_ms")),
            "result": ev.get("result") if ev.get("result") in ("ok", "failed") else UNKNOWN}


def _usage(turns: list[dict[str, Any]] | None) -> tuple[dict[str, Any], Any, Any]:
    """One role's usage block, its model, and its USD (from `TurnRecord.usage.cost_usd`)."""
    if turns is None:
        return dict.fromkeys(ROLE_KEYS, UNKNOWN), UNKNOWN, UNKNOWN
    sums: dict[str, Any] = {"turns": len(turns)}
    pairs = (("input_tokens", "prompt_tokens"), ("output_tokens", "completion_tokens"),
             ("cache_read_tokens", "cache_read_tokens"), ("cache_write_tokens", "cache_creation_tokens"))
    usd: list[Any] = []
    for key, _ in pairs:
        sums[key] = 0
    for turn in turns:
        use = turn.get("usage") or {}
        counted = not (use.get("prompt_tokens", 0) == 0 and use.get("completion_tokens", 0) == 0)
        for key, src in pairs:
            part = use.get(src) if counted else None
            if key.startswith("cache_") and part == 0:
                part = None  # #14139: a missing cache count arrives as 0
            sums[key] = total([sums[key], part])
        usd.append(use.get("cost_usd") if counted else None)
    model = next((t.get("model") for t in turns if t.get("model")), None)
    return sums, fig(model), total(usd) if turns else 0.0


def _stale(transcript: dict[str, Any] | None, state: dict[str, Any]) -> bool:
    """#14139: a saved copy that covers fewer tasks than the run has; a later task's turns are not in it.

    Test: `tests.test_metrics.MetricsTest.test_a_transcript_saved_before_a_stopped_follow_up_task_is_unknown`.
    """
    covered = (transcript or {}).get(TASKS_COVERED)
    return isinstance(covered, int) and len(state.get("tasks") or []) > covered


def _open(transcript: dict[str, Any] | None, state: dict[str, Any]) -> bool:
    """#14139: whether `session.get_transcript` says a call left its totals open.

    What: `tokens_unknown` (a call without counts, or one the deadline cut off) or
    `uncertain_calls` (failed calls that may have been charged); both are left out when not set.
    A stale copy (`_stale`) leaves them open too.
    Test: `tests.test_metrics.MetricsTest.test_a_transcript_flagged_unknown_makes_usage_and_cost_unknown`,
    `tests.test_metrics.MetricsTest.test_a_transcript_saved_before_a_stopped_follow_up_task_is_unknown`.
    """
    record = transcript or {}
    return _stale(record, state) or record.get("tokens_unknown") is True or bool(record.get("uncertain_calls"))


def incomplete(state: dict[str, Any]) -> str | None:
    """#14192: why the run's records are incomplete, on one line, else `None`. `events_lost`: written by older code."""
    rec = state.get("records") or {}
    why = rec.get("why") if rec.get("state") == "incomplete" else state.get("events_lost")
    return " ".join(str(why).split()) if why else None


def records_state(state: dict[str, Any]) -> str:
    """#14192: `open` (the agent has not proven them yet), `complete`, `incomplete: <why>`, or `unproven`."""
    why = incomplete(state)
    return f"incomplete: {why}" if why else (state.get("records") or {}).get("state") or "unproven (older tc-run)"


def calls_known(state: dict[str, Any], events: list[dict[str, Any]]) -> bool:
    """#14192: a session that was never attached sent no event, so its calls are not known; nor are they once
    events were lost: a list of the recorded ones (kept in events.jsonl) would read as complete.

    Test: `tests.test_no_reply.OtherReplyFailureTest.test_a_refused_first_reply_or_attach_ends_the_run_with_unknown_calls`,
    `tests.test_event_loss`.
    """
    return bool(state.get("session_id") and events) and not incomplete(state)


def has_signer(state: dict[str, Any]) -> bool:
    return state.get("model") in ("live", "fake-upstream") and bool(state.get("signer_log"))


def signer_spend(state: dict[str, Any], events: list[dict[str, Any]]) -> signer_cost.Spend | None:
    """#14193: what the run's signer logged, for a run that has one; its log is outside the run directory."""
    if not has_signer(state):
        return None
    return signer_cost.read(state["signer_log"], state["times"]["started"], events if calls_known(state, events) else None)


def build(state: dict[str, Any], events: list[dict[str, Any]],
          transcript: dict[str, Any] | None, updated_at: str | None = None) -> dict[str, Any]:
    """The full `metrics.json` document."""
    times = state["times"]
    calls: Any = ([_call(e) for e in events if e.get("kind") == "llm_responded"]
                  if calls_known(state, events) else UNKNOWN)
    first = next((e["at"] for e in events if e.get("kind") == "llm_responded"), None)
    turns = (transcript or {}).get("turns") if transcript else None
    pm_turns = None if turns is None else [t for t in turns if t.get("role") == "pm"]
    coder_turns = None if turns is None else [t for t in turns if t.get("role") != "pm"]
    pm_use, pm_model, pm_usd = _usage(pm_turns)
    coder_use, coder_model, coder_usd = _usage(coder_turns)
    measured = [pm_usd, coder_usd]
    lost = bool(incomplete(state))       # #14192: the saved transcript may miss the last turns
    if lost or _open(transcript, state):
        # #14139: a cut-off or failed call has no turn, so neither role's sums are its totals;
        # a stale copy also lacks the later tasks' turns, so the turn count is open too.
        open_keys = ROLE_KEYS if lost or _stale(transcript, state) else ROLE_KEYS[1:]
        for use in (pm_use, coder_use):
            use.update(dict.fromkeys(open_keys, UNKNOWN))
        pm_usd = coder_usd = UNKNOWN
    compute = state.get("compute_usd")
    model_usd = priced = total([pm_usd, coder_usd])
    spend = signer_spend(state, events)
    settled = spend is not None and spend.settled and work_status(state) != "running"
    if spend:                               # #14193: the signer's price, never a sum of two sources
        pm_usd, coder_usd = (fig(spend.roles[role] if settled else None) for role in signer_cost.ROLES)
        model_usd, measured = spend.usd if settled else UNKNOWN, [spend.measured_usd]
    elif has_signer(state):                 # its log cannot be read: a call may be open
        pm_usd = coder_usd = model_usd = UNKNOWN
    cost_total = total([model_usd, compute])
    budget = state.get("budget_usd")
    teardown = state.get("teardown") or {}
    tasks = [{"started": t["started"], "ended": fig(t.get("ended")),
              "duration_ms": fig(ms_between(t["started"], t.get("ended"))), "status": t["status"]}
             for t in state.get("tasks") or []]
    tr = state.get("test_run") or {}
    transcript_tokens = total([pm_use[k] for k in ROLE_KEYS[1:]] + [coder_use[k] for k in ROLE_KEYS[1:]])
    doc = {
        "schema_version": SCHEMA_VERSION,
        "updated_at": updated_at or now_iso(),
        "run": {"run_id": state["run_id"], "session_id": fig(state.get("session_id")),
                "repo": state["repo"], "sha": state["sha"], "task": state["task"], "mode": "directed",
                "work_status": work_status(state), "accepted": accepted(state),
                "node": {"provider": state["node_provider"], "instance_type": state["node_instance_type"],
                         "region": state["node_region"], "status": fig(state.get("node_status"))}},
        "times": {"started": times["started"], "checkout_done": fig(times.get("checkout_done")),
                  "first_response": fig(first), "ended": fig(times.get("ended")),
                  "duration_ms": fig(ms_between(times["started"], times.get("ended"))),
                  "tasks": tasks},
        "models": {"pm": pm_model if pm_model != UNKNOWN else fig(state.get("pm_model")),
                   "coder": coder_model},
        "usage": {"pm": pm_use, "coder": coder_use},
        "calls": calls,
        "cost": {"pm_usd": pm_usd, "coder_usd": coder_usd, "model_usd": model_usd,
                 "compute_usd": fig(compute),
                 "known_usd": round(known_part([model_usd] if model_usd != UNKNOWN else measured)
                                    + known_part([compute]), 6),
                 "total_usd": cost_total, "budget_usd": fig(budget),
                 "budget_left_usd": total([budget, -cost_total if cost_total != UNKNOWN else None]),
                 "cost_basis": "signer" if spend else "price-table",
                 "is_worst_case": spend.is_worst_case if spend and (spend.is_worst_case or model_usd != UNKNOWN) else UNKNOWN,
                 "is_final": (teardown.get("result") in ("clean", "leftovers") or bool(state.get("work"))
                              and (state.get("cleanup") or {}).get("result") == "clean") and compute is not None
                 and (settled or not has_signer(state))},
        "test": {"command": fig(tr.get("command")), "exit_code": fig(tr.get("exit_code"))},
        "teardown": {"result": fig(teardown.get("result")), "leftover": fig(teardown.get("leftover"))},
        "reconciliation": {"signer_tokens": UNKNOWN, "transcript_tokens": transcript_tokens,
                           "signer_usd": model_usd if spend else UNKNOWN, "transcript_usd": priced,
                           "mismatch": UNKNOWN},
    }
    return doc


def accepted(state: dict[str, Any]) -> Any:
    """#14140: a fake-upstream rehearsal never counts as acceptance, whatever run.json says."""
    if state.get("upstream") == "fake" or state.get("model") == "fake-upstream":
        return False
    return fig(state.get("accepted"))


def _keys(value: Any) -> Any:
    if isinstance(value, dict):
        return {k: _keys(v) for k, v in value.items()}
    return None


def _walk(value: Any, path: str, problems: list[str]) -> None:
    if value is None or value == "":
        problems.append(f"{path}: {value!r} is not allowed; use \"unknown\"")
    elif isinstance(value, dict):
        for key, inner in value.items():
            _walk(inner, f"{path}.{key}" if path else key, problems)
    elif isinstance(value, list):
        for i, inner in enumerate(value):
            _walk(inner, f"{path}[{i}]", problems)
    elif isinstance(value, str) and value.lower() == UNKNOWN and value != UNKNOWN:
        problems.append(f"{path}: spell unknown as \"unknown\"")


def _num(v: Any) -> bool:
    return isinstance(v, (int, float)) and not isinstance(v, bool)


def validate(doc: dict[str, Any]) -> list[str]:
    """Every way `doc` breaks the schema-1 rules; empty when it is valid."""
    problems: list[str] = []
    if _keys(doc) != _keys(REFERENCE_KEYS):
        problems.append("key set differs from schema 1")
    _walk(doc, "", problems)
    if doc.get("schema_version") != SCHEMA_VERSION:
        problems.append("schema_version must be 1")
    run, cost = doc.get("run", {}), doc.get("cost", {})
    if run.get("mode") != "directed":
        problems.append("run.mode must be directed")
    if run.get("work_status") not in WORK_STATUSES:
        problems.append(f"run.work_status {run.get('work_status')!r}")
    if run.get("node", {}).get("status") not in NODE_STATUSES | {UNKNOWN}:
        problems.append("run.node.status")
    if run.get("accepted") not in (True, False, UNKNOWN):
        problems.append("run.accepted")
    if not _num(cost.get("known_usd")):
        problems.append("cost.known_usd must be a number")
    for key in ("pm_usd", "coder_usd", "model_usd", "compute_usd", "total_usd",
                "budget_usd", "budget_left_usd"):
        if not (_num(cost.get(key)) or cost.get(key) == UNKNOWN):
            problems.append(f"cost.{key} must be a number or \"unknown\"")
    if total([cost.get("model_usd"), cost.get("compute_usd")]) != cost.get("total_usd"):
        problems.append("cost.total_usd != model_usd + compute_usd (unknown if either is)")
    calls = doc.get("calls")
    if calls != UNKNOWN and (not isinstance(calls, list) or any(sorted(c) != sorted(CALL_KEYS) for c in calls)):
        problems.append("calls")
    tasks = doc.get("times", {}).get("tasks")
    if tasks != UNKNOWN and (not isinstance(tasks, list) or any(sorted(t) != sorted(TASK_KEYS) for t in tasks)):
        problems.append("times.tasks")
    td = doc.get("teardown", {})
    if td.get("leftover") == [] and td.get("result") != "clean":
        problems.append("teardown.leftover [] only after a clean check")
    return problems


def write(run_dir: RunDir, state: dict[str, Any], events: list[dict[str, Any]],
          transcript: dict[str, Any] | None) -> dict[str, Any]:
    """Build, validate, and atomically replace `metrics.json` and `measurements.json`."""
    from . import measurements

    stamp = now_iso()
    doc = build(state, events, transcript, updated_at=stamp)
    problems = validate(doc)
    if problems:
        raise ValueError("metrics.json would break schema 1: " + "; ".join(problems))
    extra = measurements.build(state, events, updated_at=stamp)
    problems = measurements.validate(extra)
    if problems:
        raise ValueError("measurements.json is invalid: " + "; ".join(problems))
    write_atomic(run_dir.metrics, dump_json(doc))
    write_atomic(run_dir.path / "measurements.json", dump_json(extra))
    return doc
