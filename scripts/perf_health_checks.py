#!/usr/bin/env python3
"""perf_health_checks.py: known-answer, count, freshness and footprint checks for
trusty-search and trusty-memory, at any load (#14231).

Why: search answers got worse on four days in December and nobody was told. A
  check with a known answer, run on every timer tick, sees that within 30 min.
What: `tick` makes the read-only calls of the data file, grades them, replaces
  the state file and appends the alerts that are due. Delivery of alerts is not
  done here. It never sends a memory recall, which would raise the rank of the
  drawers it returns. Modules: scripts/lib/perf_health_{calls,rules,state}.py.

Usage:
  python3 -I scripts/perf_health_checks.py tick --data FILE --state-dir DIR [--max-seconds N]
  python3 -I scripts/perf_health_checks.py init --state-dir DIR
      mark the next tick as the first, so its missing state is no alert
  python3 -I scripts/perf_health_checks.py pause --state-dir DIR --minutes N --reason TEXT
  python3 -I scripts/perf_health_checks.py resume --state-dir DIR
  The last stdout line is a one-line summary.
Exit: 0 ok; 10 warn: a first failure, a value over its warn limit, or paused;
  11 alert: a check is in the bad state; 20 the run itself failed; 2 usage.
  A known failure that has not changed exits 0 and is counted in the summary.
Test: scripts/tests/test_perf_health_checks.py
"""

import argparse
import fcntl
import json
import os
import signal
import sys
import threading
import time
from pathlib import Path

sys.dont_write_bytecode = True  # leave no __pycache__ in the checkout
sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))

import perf_health_calls as calls_mod  # noqa: E402
import perf_health_rules as rules  # noqa: E402
import perf_health_state as store  # noqa: E402

OK, WARN, ALERT, RUN_FAILED = 0, 10, 11, 20


class RunError(Exception):
    """The run could not be done; no state was written."""


def _alert(name, change, result, entry, before, load, now):
    """One line for the timer to deliver. The id is saved with the state, so a retry keeps it."""
    def shown(epoch):
        return store.iso(epoch) if epoch is not None else "unknown"
    text = f"{name} is bad since {shown(entry['since'])}: {result['detail']}" if change == "bad" \
        else f"{name} recovered, it was bad since {shown(before)}: {result['detail']}"
    if load:
        text += f" (load L15 {load[2]:.1f})"
    return {"id": f"{name}|{change}|{int(now)}", "ts": store.iso(now), "check": name,
            "change": change, "text": " ".join(text.split())}


def _apply(state, spec, result, load, now, limits):
    """Record one result in the state; add its alert to the outbox when one is due."""
    entry = {**store.new_entry(), **state["checks"].get(spec["id"], {})}
    before = entry["since"]
    change = store.advance(entry, result, now, spec.get("fail_after", limits["fail_after"]),
                           spec.get("known_failure", {}).get("code"))
    entry.update(result=result["status"], code=result["code"], detail=result["detail"],
                 load=load, last_run=now)
    state["checks"][spec["id"]] = entry
    if change:
        state["outbox"].append(_alert(spec["id"], change, result, entry, before, load, now))


def _summary(state, live, paused, data, load, seconds):
    """(exit code, one line)."""
    entries = {i: state["checks"][i] for i in live}
    bad = sorted(i for i, e in entries.items() if e["state"] == "bad")
    weak = sorted(i for i, e in entries.items() if e["state"] not in ("bad", "known")
                  and e["result"] in ("fail", "warn", "blocked"))
    changing = [i for i, e in entries.items() if e["state"] == "known" and e["target"] != "known"]
    code = ALERT if bad else WARN if weak or changing or paused else OK
    word = {OK: "ok", WARN: "warn", ALERT: "alert"}[code]

    def named(ids):
        return "" if not ids else " (" + ", ".join(f"{i} {entries[i]['code']}" for i in ids) + ")"

    def field(product):
        failed, warned = ([i for i in ids if i.startswith(product + ".")]
                          for ids in (bad, weak + changing))
        return f"{product}: {len(failed)} bad{named(failed)} {len(warned)} warn{named(warned)}"
    parts = [f"{len(entries)} checks", field("memory"), field("search"), field("engine"),
             f"{sum(e['state'] == 'known' for e in entries.values())} known",
             f"{sum(e['result'] == 'ungraded' for e in entries.values())} ungraded",
             f"{len(data['not_checked'])} not checked", f"{len(state['outbox'])} alerts written",
             "load " + ("/".join(f"{v:.1f}" for v in load) if load else "unknown"),
             f"{seconds:.1f} s"]
    if paused:
        parts.insert(0, state["checks"]["engine.pause"]["detail"].replace("\n", " "))
    return code, f"perf-health {word}: " + ", ".join(parts)


def _load_data(path):
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
        rules.validate(data)
    except OSError as exc:
        raise RunError(f"data file not readable ({type(exc).__name__})")
    except ValueError:
        raise RunError("data file is not JSON")
    except rules.DataError as exc:
        raise RunError(f"data file: {exc}")
    return data


def tick(data_path, folder, max_seconds, now=None, load_fn=calls_mod.read_load):
    """One run of every check: (exit code, summary line)."""
    begun = time.monotonic()
    now = time.time() if now is None else now
    data = _load_data(data_path)
    limits = data["limits"]
    folder.mkdir(parents=True, exist_ok=True)
    lock = open(folder / "lock", "w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        lock.close()
        raise RunError("another run holds the lock")
    with lock:
        state, fault = store.load_state(folder)
        store.flush_alerts(folder, state["outbox"])  # left by a run killed before its flush
        state["outbox"] = []
        load = load_fn()
        verdict = rules.outcome("fail", *fault) if fault else rules.outcome("ok", detail="readable")
        _apply(state, {"id": "engine.state", "fail_after": 1}, verdict, load, now, limits)
        paused, verdict = store.read_pause(folder, state, now, limits["pause_max_h"] * 3600)
        _apply(state, {"id": "engine.pause", "fail_after": 1}, verdict, load, now, limits)
        if not paused:
            # The reserve is for grading and the state write.
            deadline = begun + max_seconds - min(5, max_seconds * 0.1) - 1
            replies = calls_mod.run_calls(data["calls"], limits["call_timeout_s"], deadline, load_fn)
            ctx = {"now": now, "series": state["series"], "daily": state["daily"],
                   "checks": state["checks"]}
            for spec in data["checks"]:
                _apply(state, spec, rules.grade(spec, replies, ctx),
                       replies[spec["calls"][0]]["load"], now, limits)
        listed = ["engine.state", "engine.pause"] + [c["id"] for c in data["checks"]]
        state["checks"] = {i: state["checks"][i] for i in listed if i in state["checks"]}
        state["series"] = {i: p for i, p in state["series"].items() if i in listed}
        state["last_run"] = now
        store.write_atomic(folder / store.STATE, state)
        store.flush_alerts(folder, state["outbox"])
        if (folder / store.MARKER).exists():
            (folder / store.MARKER).unlink()
        return _summary(state, list(state["checks"]), paused, data, load,
                        time.monotonic() - begun)


def _stop(reason):
    """End the process at once, hung threads and children included."""
    calls_mod.kill_live()
    sys.stdout.write(f"perf-health failed: {reason}\n")
    sys.stdout.flush()
    os._exit(RUN_FAILED)


def _number(low):
    def parse(text):
        value = float(text)
        if not low < value < 1e9:
            raise ValueError
        return value
    return parse


def main(argv):
    parser = argparse.ArgumentParser(description="Memory and Search health checks (#14231)")
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("tick", "init", "pause", "resume"):
        cmd = sub.add_parser(name)
        cmd.add_argument("--state-dir", required=True, type=Path)
        if name == "tick":
            cmd.add_argument("--data", required=True)
            cmd.add_argument("--max-seconds", type=_number(1), default=120.0)
        if name == "pause":
            cmd.add_argument("--minutes", type=_number(0), required=True)
            cmd.add_argument("--reason", required=True)
    args = parser.parse_args(argv)
    folder = args.state_dir
    try:
        if args.command == "tick":
            signal.signal(signal.SIGTERM, lambda *_: _stop("stopped by SIGTERM"))
            guard = threading.Timer(args.max_seconds, _stop,
                                    [f"over the {args.max_seconds:g} s bound"])
            guard.daemon = True
            guard.start()
            code, line = tick(args.data, folder, args.max_seconds)
            guard.cancel()
            print(line, flush=True)
            calls_mod.kill_live()
            os._exit(code)  # an abandoned call thread must not hold the exit
        folder.mkdir(parents=True, exist_ok=True)
        if args.command == "init":
            if (folder / store.STATE).exists():
                raise RunError("a state file exists already")
            (folder / store.MARKER).touch()
            print("perf-health: the next tick is the first run")
        elif args.command == "pause":
            now = time.time()
            store.write_atomic(folder / store.PAUSE, {
                "since": now, "until": now + args.minutes * 60, "reason": args.reason})
            print(f"perf-health: paused until {store.iso(now + args.minutes * 60)}")
        else:
            (folder / store.PAUSE).unlink(missing_ok=True)
            print("perf-health: pause cleared")
        return OK
    except (RunError, OSError) as exc:
        reason = exc if isinstance(exc, RunError) else f"file error ({type(exc).__name__})"
    except Exception as exc:
        reason = f"internal error ({type(exc).__name__})"
    print(f"perf-health failed: {reason}", flush=True)
    return RUN_FAILED


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
