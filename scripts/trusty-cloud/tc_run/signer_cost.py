"""What a run's model calls cost, from its signer's log (#14193).

Why: the signer prices every call it signs; the transcript of a live run often has no price, so its cost read 0.0.
What: `read` sums the `call` lines between the run's own signer start and the next start. The sum is the run's total only
when no call can be missing: the signer has stopped with no call in flight, and what it says it spent is that sum. While
it lives, a call may be open that nobody reported: tcode reports one call when its AWS client left a stalled attempt and
tried again, and the signer still reads that first attempt. The log names no role. So a call is matched to tcode's
`llm_responded` event by its four token counts; equal counts have an equal price, so which of two equal calls is whose
does not matter. A role's cost is given only when every call that cost something is matched, else both roles are
unknown. A failed call has no counts to match, so its role is unknown. A role is 0.0 only when tcode reported no call
of it.
Test: `tests.test_signer_cost`.
"""
# #14193: signer cost.

from __future__ import annotations

import collections
import dataclasses
import json
from decimal import Decimal, InvalidOperation
from typing import Any

ROLES = ("pm", "coder")
SIGNER_TOKENS = ("input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens")
EVENT_TOKENS = ("prompt_tokens", "completion_tokens", "cache_read_tokens", "cache_write_tokens")
STAMP = len("2026-12-26T00:00:00.000")      # the signer writes `+00:00`, tc-run `Z`; both are UTC with milliseconds


@dataclasses.dataclass(frozen=True)
class Spend:
    """The signer's figures for one run."""

    usd: float                      # every logged call
    measured_usd: float             # without the calls booked at their worst case: a lower bound
    is_worst_case: bool
    settled: bool                   # no call can be missing from `usd`
    roles: dict[str, float | None]  # per role; None when a call could not be matched


def _lines(path: str, started: str) -> tuple[list[dict[str, Any]], bool] | None:
    """The lines after the last signer start before `started`, up to the next start, and whether all could be read."""
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            rows = handle.read().split("\n")[:-1]           # after the last newline: a line still being written
    except OSError:
        return None
    found: list[dict[str, Any]] | None = None
    whole = True
    for row in rows:
        try:
            rec = json.loads(row)
        except json.JSONDecodeError:
            rec = None
        if not isinstance(rec, dict):
            whole = False
        elif rec.get("event") != "start":
            if found is not None:
                found.append(rec)
        elif str(rec.get("time", ""))[:STAMP] <= started[:STAMP]:
            found, whole = [], True
        else:
            break                                           # a later run's signer
    return None if found is None else (found, whole)


def _usd(text: Any) -> Decimal | None:
    try:
        usd = Decimal(text)
    except (TypeError, ValueError, InvalidOperation):
        return None
    return usd if usd.is_finite() and usd >= 0 else None


def _roles(calls: list[tuple[tuple[Any, ...], Decimal, bool]], events: list[dict[str, Any]]) -> dict[str, float | None]:
    """Each role's cost; None unless every call that cost something is one of tcode's good calls and the reverse."""
    unknown: dict[str, float | None] = dict.fromkeys(ROLES)
    price: dict[tuple[Any, ...], Decimal] = {}
    paid: collections.Counter[tuple[Any, ...]] = collections.Counter()
    for tokens, usd, worst in calls:
        if usd == 0 and not worst:
            continue                                        # a refused or failed call that was not charged
        if worst or price.setdefault(tokens, usd) != usd:
            return unknown
        paid[tokens] += 1
    seen: collections.Counter[tuple[Any, ...]] = collections.Counter()
    sums, failed = dict.fromkeys(ROLES, Decimal(0)), set()
    for event in events:
        if event.get("result") != "ok":
            failed.add(event.get("role"))
            continue
        # tcode stores a missing cache count as 0, or says "unknown"; the signer then has 0.
        tokens = tuple(0 if n in (None, "unknown") and "cache" in key else n
                       for key, n in ((key, event.get(key)) for key in EVENT_TOKENS))
        if event.get("role") not in ROLES or tokens not in price:
            return unknown
        seen[tokens] += 1
        sums[event["role"]] += price[tokens]
    if seen != paid or not failed <= set(ROLES):
        return unknown
    return {role: None if role in failed else round(float(usd), 6) for role, usd in sums.items()}


def read(path: str, started: str, events: list[dict[str, Any]] | None) -> Spend | None:
    """The run's spend; None when the log cannot be read or has no start line of this run's signer.

    `events`: the run's event envelopes, or None when they are not known to be complete.
    """
    log = _lines(path, started)
    if log is None:
        return None
    lines, whole = log
    calls: list[tuple[tuple[Any, ...], Decimal, bool]] = []
    stop = None
    for rec in lines:
        if rec.get("event") == "stop":
            stop = rec
        if rec.get("event") != "call":
            continue
        if (usd := _usd(rec.get("cost_usd"))) is None:
            whole = False
            continue
        # A call with no plain "this is measured" counts as a worst case.
        calls.append((tuple(rec.get(k) for k in SIGNER_TOKENS), usd, rec.get("cost_is_worst_case") is not False))
    usd = sum((c[1] for c in calls), Decimal(0))
    roles = dict.fromkeys(ROLES)
    if events is not None:
        roles = _roles(calls, [e.get("event") or {} for e in events if e.get("kind") == "llm_responded"])
    settled = whole and stop is not None and stop.get("calls_in_flight") == 0 and _usd(stop.get("spent_usd")) == usd
    return Spend(usd=round(float(usd), 6), measured_usd=round(float(sum((c[1] for c in calls if not c[2]), Decimal(0))), 6),
                 is_worst_case=any(c[2] for c in calls), settled=settled, roles=roles if settled else dict.fromkeys(ROLES))
