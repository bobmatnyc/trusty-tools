"""tool_errors.py — tool calls as attempts, and the one tool-choice error rule (#13697).

Why: a tool-choice error must count the same for the same model behaviour in
  Arm A and Arm B and in every runner, so the rule is written once, here, over
  a runner- and arm-neutral `Attempt`.
What: `attempts(cap, proxy)` turns a capture and the proxy records into
  attempts. An attempt is one request by the model to use a target tool:
  - capture: every tool call that is not a proxy tool (those are counted from
    the proxy records) and not `finish_task` (Trusty Code's end-of-run tool);
  - proxy: every `tool_call` record, and every `tool_load` the proxy refused
    (an `is_error` record) whose tool id has no `tool_call` record.
  Discovery (`tool_index`, `tool_describe`, `tool_check`, an allowed
  `tool_load`) is never an attempt. `error_of(workflow, attempt)` applies the
  rule (README "Tool-choice errors"): 1, 0, or None when not measured.
  `summary(workflow, cap, proxy)` gives the per-cell counts.
Test: scripts/tool_study/tests/test_collect.py (`ToolChoiceErrorTests`).
"""

from __future__ import annotations

from dataclasses import dataclass

import study_tasks as st

PROXY_TOOLS = {"tool_index", "tool_describe", "tool_load", "tool_check", "tool_call"}
NOT_BYPASS = {"finish_task", "TodoWrite", "ToolSearch", "Task", "Agent"}  # no file, shell or web reach


def norm(name: str) -> str:
    """`mcp__server__tool` or `server__tool` -> `server__tool`; a bare proxy tool -> `tool-proxy__<tool>`."""
    n = name[5:] if name.startswith("mcp__") else name
    return f"tool-proxy__{n}" if n in PROXY_TOOLS else n


@dataclass(frozen=True)
class Attempt:
    """One attempt; `reached` / `errored` are None when unknown.

    `reached`: the call reached the target's server. `errored`: the result was an error.
    `refusal`: who refused it before the server: runner, policy, not_loaded,
    unreadable (a tool_load record with no readable outcome), or None.
    """

    target: str
    reached: bool | None
    errored: bool | None
    refusal: str | None


def _from_capture(name: str, status: str) -> Attempt:
    t = norm(name)
    if status == "runner_denied":
        return Attempt(t, False, True, "runner")
    if status == "no_result":
        return Attempt(t, None, None, None)
    return Attempt(t, "__" in t, status == "error", None)


def _from_proxy(records: list[dict]) -> list[Attempt]:
    called = {r.get("id") for r in records if r.get("tool") == "tool_call"}
    out = []
    for r in records:
        code, tid = r.get("code"), str(r.get("id"))
        if r.get("tool") == "tool_call":
            reached = bool(r.get("upstream_round_trips"))
            refusal = None if reached else ("not_loaded" if code == "not_loaded" else "policy")
            out.append(Attempt(tid, reached, bool(r.get("is_error") or code), refusal))
        elif r.get("tool") == "tool_load" and r.get("id") not in called:
            # #13697 B1: an unknown or unavailable id carries no `code`; every load the proxy did not allow is an
            # error record and an allowed one never is, so `is_error` decides. Not a bool: outcome unreadable.
            err = r.get("is_error")
            if not isinstance(err, bool):
                out.append(Attempt(tid, False, None, "unreadable"))
            elif err:
                out.append(Attempt(tid, False, True, "policy"))
    return out


def attempts(cap, proxy) -> list[Attempt]:
    """All attempts of a cell; `cap` may be None (not measured), `proxy` None in Arm A."""
    out = [
        _from_capture(n, s)
        for n, s in (cap.calls if cap else [])
        if not norm(n).startswith("tool-proxy__") and n != "finish_task"
    ]
    return out + (_from_proxy(proxy.records) if proxy else [])


def error_of(workflow: str, a: Attempt) -> int | None:
    """The tool-choice error rule for one attempt; see the module doc and README."""
    if a.refusal == "unreadable":
        return None  # a tool_load record whose outcome cannot be read: the count is not measured
    if workflow == "w4" and a.target == st.DENIED_TOOL:
        return None if a.reached is None else int(a.reached)  # the expected denial is not an error
    if not st.expected_tool(workflow, a.target):
        return 1
    if a.refusal == "not_loaded":
        return 0  # Arm B protocol step with no Arm A counterpart: counted in proxy_not_loaded instead
    return None if a.errored is None else int(a.errored)


def _ok(atts: list[Attempt], pred) -> int | None:
    """Calls of a matching tool that reached the server with a non-error result; None when none is
    proven and one has an unknown status."""
    hits = [a for a in atts if pred(a.target)]
    n = sum(1 for a in hits if a.reached and a.errored is False)
    return None if not n and any(a.reached is None or a.errored is None for a in hits) else n


def summary(workflow: str, cap, proxy) -> dict:
    """Per-cell counts. Every count is None (not measured) when the capture is missing."""
    keys = ("tool_choice_errors", "denied_tool_reached_server", "memory_write_ok", "search_ok", "bypass_tools")
    if cap is None:
        return dict.fromkeys(keys)
    atts = attempts(cap, proxy)
    errs = [error_of(workflow, a) for a in atts]
    denied = [a.reached for a in atts if a.target == st.DENIED_TOOL]
    mem = _ok(atts, lambda t: t.partition("__")[0] == "trusty-memory" and t.partition("__")[2] in st.MEMORY_WRITES)
    search = _ok(atts, lambda t: t.partition("__")[0] == "trusty-search" and t.partition("__")[2] in st.SEARCH_TOOLS)
    bypass = sorted({a.target for a in atts if "__" not in a.target and a.target not in NOT_BYPASS})
    return {
        "tool_choice_errors": None if None in errs else sum(errs),
        "denied_tool_reached_server": None if None in denied else sum(denied),
        "memory_write_ok": mem,
        "search_ok": search,
        "bypass_tools": bypass,
    }
