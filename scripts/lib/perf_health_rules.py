"""perf_health_rules.py: grade the replies for perf_health_checks.py (#14231).

Why: queries, expected answers and limits live in the data file, so a check is
  added or changed there and not in code.
What: `validate` refuses a data file the engine cannot run in full. `grade`
  returns one outcome for one check: `status`, `code`, `detail`. Status is
    ok | warn | fail  the check was graded;
    blocked           a call it needs failed; the `reply` check named in
                      `blocked_by` carries that failure, so one cause is one alert;
    ungraded          the limit does not apply now (load, too few samples).
  blocked and ungraded are recorded and never count as a pass.
Test: scripts/tests/test_perf_health_checks.py
"""

import re
import statistics
from datetime import datetime, timedelta, timezone

from perf_health_calls import KINDS, TYPES, dig, rpc_allowed

DAY_S = 86400
GIB = 1 << 30
DAYS_KEPT = 60


class DataError(Exception):
    """The data file cannot be run."""


def outcome(status, code="", detail=""):
    return {"status": status, "code": code, "detail": detail}


def parse_time(text):
    """Epoch seconds of an RFC 3339 time. Any fraction is dropped (Python 3.9)."""
    match = re.fullmatch(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(?:\.\d+)?(Z|([+-])(\d\d):(\d\d))",
                         text if isinstance(text, str) else "")
    if not match:
        raise ValueError("not an RFC 3339 time")
    zone = timezone.utc
    if match.group(3):
        offset = timedelta(hours=int(match.group(4)), minutes=int(match.group(5)))
        zone = timezone(-offset if match.group(3) == "-" else offset)
    return datetime.fromisoformat(match.group(1)).replace(tzinfo=zone).timestamp()


def _reply(spec, calls, ctx):
    bad = [c for c in spec["calls"] if not calls[c]["ok"]]
    if not bad:
        return outcome("ok", detail=f"{len(spec['calls'])} calls answered")
    return outcome("fail", calls[bad[0]]["code"], "; ".join(calls[c]["detail"] for c in bad))


def _query(spec, calls, ctx):
    rows = calls[spec["calls"][0]]["data"]["results"]
    want, found = spec["expect"], None
    shown = want.rpartition("/")[2]  # a path can name the other product's crate (#14231)
    if not rows:
        return outcome("fail", "empty", f"no results, expected {shown}")
    for rank, row in enumerate(rows, 1):
        text = str(row.get(spec["field"]) or "")
        # A digit after the literal would be another issue number.
        hit = text == want if spec["match"] == "equals" else re.search(
            re.escape(want) + r"(?!\d)", text)
        if hit:
            found = rank
            break
    place = f"at rank {found}" if found else f"not in the {len(rows)} results"
    text = f"{shown} {place}, limit rank {spec['top']}"
    if found and found <= spec["top"]:
        return outcome("ok", detail=text)
    return outcome("fail", "wrong-answer", text)


def _flag(spec, calls, ctx):
    """One field, one state: a second flag must be heard while a first one lasts.

    Bad when the value is set (not null, false, 0 or empty), or equals `bad` when
    the check gives it. An absent field is malformed unless `optional`.
    """
    for call in spec["calls"]:
        parent, _, last = spec["path"].rpartition(".")
        data = calls[call]["data"]
        holder = dig(data, parent) if parent else data
        if not isinstance(holder, dict) or last not in holder:
            if spec.get("optional"):
                continue
            return outcome("fail", "malformed", f"{call}: field {spec['path']} is absent")
        value = holder[last]
        if value == spec["bad"] if "bad" in spec else value:
            return outcome("fail", "degraded", f"{call}: {spec['path']} is set")
    return outcome("ok", detail="not set")


def _freshness(spec, calls, ctx):
    """Stale is an old index and a newer commit in the checkout it was built from.

    The time is meta.last_indexed of a query reply, the corpus file's mtime. The
    file watcher moves it, and so does a daemon start: a stale index can look
    fresh for `max_age_h` after one. last_indexed of index.status is the last
    reindex, which the watcher does not move.
    """
    try:
        last = parse_time(dig(calls[spec["calls"][0]]["data"], spec["field"]))
    except ValueError:
        return outcome("fail", "malformed", f"{spec['field']} is not a time")
    age_h = (ctx["now"] - last) / 3600
    if age_h < -1:
        return outcome("fail", "malformed", f"{spec['field']} is in the future")
    if age_h <= spec["max_age_h"]:
        return outcome("ok", detail=f"age {age_h:.1f} h")
    main = calls[spec["source_call"]]
    if not main["ok"]:
        return outcome("fail", "source-unreadable",
                       f"age {age_h:.1f} h, cannot compare: source commit time not readable")
    if main["data"]["value"] <= last:
        return outcome("ok", detail=f"age {age_h:.1f} h, no source commit since")
    return outcome("fail", "stale", f"age {age_h:.1f} h, limit {spec['max_age_h']} h, "
                                    "the indexed checkout has a newer source commit")


def _count_drop(spec, calls, ctx):
    """Compare with the highest count of the last day and the newest one before it.

    The older point keeps a fall that happened while no tick ran visible for a day.
    While the check fails, the highest point is kept at any age: a loss that lasts
    must not become the reference and read as a recovery.
    """
    now = ctx["now"]
    value = dig(calls[spec["calls"][0]]["data"], spec["field"])
    points = [p for p in ctx["series"].get(spec["id"], []) if p[0] <= now]
    older = [p for p in points if now - p[0] > DAY_S]
    entry = ctx["checks"].get(spec["id"], {})
    if older and {"bad", "known"} & {entry.get("state"), entry.get("target")}:
        older = [max(older, key=lambda p: p[1])]
    points = older[-1:] + [p for p in points if now - p[0] <= DAY_S]
    reference = max([p[1] for p in points] or [value])
    ctx["series"][spec["id"]] = points + [[now, value]]
    fall = 100.0 * (reference - value) / reference if reference else 0.0
    _record_day(ctx, spec["id"], value, fall)
    text = f"count {value}, {fall:.1f} % under the reference {reference}, " \
           f"limit {spec['max_drop_pct']} %"
    if fall > spec["max_drop_pct"] or value == 0:
        return outcome(spec["on_drop"], "count-drop", text)
    return outcome("ok", detail=text)


def _record_day(ctx, name, value, fall):
    """Keep one row a UTC day, so a limit can be set from measured daily change.

    `change_pct` compares the day's last count with the last count of the row
    before; `max_fall_pct` is the largest fall graded that day.
    """
    days = ctx["daily"].setdefault(name, [])
    date = datetime.fromtimestamp(ctx["now"], timezone.utc).strftime("%Y-%m-%d")
    if not days or days[-1]["date"] != date:
        days.append({"date": date, "max_fall_pct": 0.0})
    row, before = days[-1], days[-2]["count"] if len(days) > 1 else None
    row.update(count=value, max_fall_pct=round(max(row["max_fall_pct"], fall), 3),
               change_pct=round(100.0 * (value - before) / before, 3) if before else None)
    del days[:-DAYS_KEPT]


def _footprint(spec, calls, ctx):
    size = calls[spec["calls"][0]]["data"]["bytes"] / GIB
    for status, limit in (("fail", spec["alert_gib"]), ("warn", spec["warn_gib"])):
        if size > limit:
            return outcome(status, "over-limit", f"{size:.2f} GiB, limit {limit}")
    return outcome("ok", detail=f"{size:.2f} GiB, limit {spec['alert_gib']}")


def _latency(spec, calls, ctx):
    used = [calls[c] for c in spec["calls"]]
    if any(c["load"] is None for c in used):
        return outcome("fail", "load-unreadable", "load average not readable")
    tick = statistics.median(c["seconds"] for c in used)
    load = max(c["load"][2] for c in used)
    if load >= spec["max_l15"]:
        return outcome("ungraded", "load", f"{tick:.2f} s at L15 {load:.1f}, not graded")
    keep = [p for p in ctx["series"].get(spec["id"], [])
            if 0 <= ctx["now"] - p[0] <= spec["window_s"]]
    keep = (keep + [[ctx["now"], tick]])[-spec["ticks"]:]
    ctx["series"][spec["id"]] = keep
    if len(keep) < spec["ticks"]:
        return outcome("ungraded", "few-samples", f"{tick:.2f} s, {len(keep)} of {spec['ticks']}")
    median = statistics.median(p[1] for p in keep)
    if median > spec["max_s"]:
        return outcome("fail", "slow", f"median {median:.2f} s, limit {spec['max_s']}")
    return outcome("ok", detail=f"median {median:.2f} s, limit {spec['max_s']}")


NUM, TEXT = (int, float), str
# type -> grader, the fields it needs beside id, type and calls
GRADERS = {
    "reply": (_reply, {}),
    "query": (_query, {"top": int, "field": TEXT, "match": TEXT, "expect": TEXT}),
    "flag": (_flag, {"path": TEXT}),
    "freshness": (_freshness, {"field": TEXT, "max_age_h": NUM, "source_call": TEXT}),
    "count_drop": (_count_drop, {"field": TEXT, "max_drop_pct": NUM, "on_drop": TEXT}),
    "footprint": (_footprint, {"warn_gib": NUM, "alert_gib": NUM}),
    "latency": (_latency, {"max_s": NUM, "max_l15": NUM, "ticks": int, "window_s": NUM}),
}
LIMITS = ("call_timeout_s", "fail_after", "pause_max_h")


def grade(spec, calls, ctx):
    """The outcome of one check."""
    if spec["type"] != "reply":
        failed = [c for c in spec["calls"] if not calls[c]["ok"]]
        if failed and spec.get("blocked_by"):
            return outcome("blocked", "blocked", f"no reply to grade, see {spec['blocked_by']}")
        if failed:
            return outcome("fail", calls[failed[0]]["code"], calls[failed[0]]["detail"])
    try:
        return GRADERS[spec["type"]][0](spec, calls, ctx)
    except Exception as exc:  # a check that cannot run is a failure with a reason
        return outcome("fail", "check-error", f"grading raised {type(exc).__name__}")


def _need(ok, text):
    if not ok:
        raise DataError(text)


def _validate_call(call):
    _need(isinstance(call, dict) and all(isinstance(call.get(k), str) and call[k]
                                         for k in ("id", "group", "kind")), "a call lacks a field")
    kind, name = call["kind"], call["id"]
    _need(kind in KINDS, f"call {name}: unknown kind")
    if kind == "rpc":
        _need(isinstance(call.get("socket"), str), f"call {name}: no socket")
        _need(rpc_allowed(call.get("method"), call.get("params", {})),
              f"call {name}: method is not on the read-only list")
    elif kind == "footprint":
        _need(isinstance(call.get("label"), str), f"call {name}: no label")
    else:
        argv = call.get("argv")
        _need(isinstance(argv, list) and argv and all(isinstance(a, str) for a in argv),
              f"call {name}: argv must be a list of strings")
        _need(not argv[0].rpartition("/")[2].startswith("trusty-"),
              f"call {name}: a trusty CLI may start its daemon; use rpc")
    _need(isinstance(call.get("require", {}), dict)
          and all(k in TYPES for k in call.get("require", {}).values()), f"call {name}: bad require")


def _validate_check(spec, call_ids, replies):
    _need(isinstance(spec, dict) and isinstance(spec.get("id"), str), "a check lacks an id")
    name = spec["id"]
    # One check, one product, so one alert names one product (#14231). engine. is the script's own.
    _need(name.startswith(("memory.", "search.")), f"check {name}: must start with memory. or search.")
    _need(spec.get("type") in GRADERS, f"check {name}: unknown type")
    used = spec.get("calls")
    _need(isinstance(used, list) and used and set(used) <= call_ids, f"check {name}: unknown call")
    for field, kind in GRADERS[spec["type"]][1].items():
        _need(isinstance(spec.get(field), kind) and not isinstance(spec[field], bool),
              f"check {name}: field {field} is absent or of the wrong type")
    if spec["type"] == "query":
        _need(spec["match"] in ("equals", "contains") and spec["expect"] and spec["top"] > 0,
              f"check {name}: bad match, expect or top")
    if spec["type"] == "count_drop":
        _need(spec["on_drop"] in ("warn", "fail"), f"check {name}: on_drop must be warn or fail")
    if spec["type"] == "freshness":
        _need(spec["source_call"] in call_ids, f"check {name}: unknown source_call")
    if spec["type"] == "latency":
        _need(spec["ticks"] > 0, f"check {name}: ticks must be above 0")
    # A blocked check is silent, so the check that speaks for it must cover its calls.
    if "blocked_by" in spec:
        parent = replies.get(spec["blocked_by"])
        _need(parent and set(used) <= set(parent["calls"]) and "known_failure" not in parent,
              f"check {name}: blocked_by must name a reply check over the same calls, "
              "with no known_failure")
    if "known_failure" in spec:
        known = spec["known_failure"]
        _need(isinstance(known, dict) and known.get("code") and known.get("reason"),
              f"check {name}: known_failure needs code and reason")


def validate(data):
    """Raise DataError with the first fault. Nothing is skipped without a word."""
    _need(isinstance(data, dict) and data.get("version") == 1, "version must be 1")
    limits = data.get("limits")
    _need(isinstance(limits, dict) and all(
        isinstance(limits.get(k), NUM) and not isinstance(limits[k], bool) and limits[k] > 0
        for k in LIMITS), "limits: a value is absent or not above 0")
    for part in ("calls", "checks", "not_checked"):
        _need(isinstance(data.get(part), list), f"{part} must be a list")
    _need(data["checks"], "no checks")
    for call in data["calls"]:
        _validate_call(call)
    call_ids = {c["id"] for c in data["calls"]}
    _need(len(call_ids) == len(data["calls"]), "two calls share an id")
    replies = {c["id"]: c for c in data["checks"]
               if isinstance(c, dict) and c.get("type") == "reply" and "calls" in c and "id" in c}
    for spec in data["checks"]:
        _validate_check(spec, call_ids, replies)
    _need(len({c["id"] for c in data["checks"]}) == len(data["checks"]), "two checks share an id")
    for item in data["not_checked"]:
        _need(isinstance(item, dict) and item.get("id") and item.get("reason"),
              "not_checked needs id and reason")
