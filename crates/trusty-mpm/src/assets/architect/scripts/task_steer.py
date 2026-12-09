#!/usr/bin/env python3
"""task_steer.py: append a steering entry to a task's dashboard item (stdlib only).

Why: a task card's Steering log shows every change of direction without anyone typing it; scripts/relay.sh logs each
relay that names a ledger task id (`<code>-T` and two or three characters) there (#13061, ported from the Architect prototype).
What: `append(ref, text, by)` adds {text, at, by, relayed_at, auto: true} to `steer_requests` of the open dashboard
task item whose id, `il` or `task` is `ref`, skipping a repeat of the newest entry, through scripts/dashboard-db.py
(`DASHBOARD_ROOT` picks the store). Best effort: an error goes to stderr and never reaches the caller.
CLI: task_steer.py add <ref> <text> [--by NAME]; prints `ok` or `skipped`.
Test: tests/test_task_steer.py; the relay.sh call in tests/test_relay_architect_parity.py.

Extension point (#13061, the Architect's 2026-12-09 ruling):
Why: an instance may also log the owner's answers onto tasks, which needs its own item kinds and owner name, so
  the shipped file carries `append` only.
What: an instance adds `plan_answers(items)` and `sweep_answers(items, env, dry_run)` below `append`, in its own
  copy, and calls them from its own sync script; both build on `find_task`, `list_items` and `append`. That copy
  is instance-only: an install must not overwrite an instance's task_steer.py with this file.
"""
import json
import os
import subprocess
import sys
from datetime import datetime, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
DB = os.path.join(HERE, "dashboard-db.py")
OPEN = ("open", "running", "parked", "answered", "brief_pending")
TEXT_MAX = 1300   # an il block's `next: ..; decided: ..; feedback: ..` lines, each at most 400 characters


def _now():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _db(args, env=None, stdin=None):
    return subprocess.run([sys.executable, DB, "--actor", "task-steer", *args], capture_output=True, text=True,
                          timeout=60, env=env, input=stdin)


def list_items(env=None):
    r = _db(["list", "items"], env)
    if r.returncode != 0:
        raise RuntimeError((r.stderr or r.stdout).strip()[:200])
    return json.loads(r.stdout)


def find_task(items, ref):
    """The open dashboard task item named by `ref` (its id, `il` or `task`), else None."""
    for it in items:
        d = it.get("data", {})
        if d.get("kind") == "task" and d.get("status") in OPEN and ref in (it.get("id"), d.get("il"), d.get("task")):
            return it
    return None


def entry(text, by):
    return {"text": " ".join(str(text).split())[:TEXT_MAX], "at": _now(), "by": by, "relayed_at": _now(), "auto": True}


def plan_append(items, ref, text, by):
    """(item id, version, patch) or None when there is no open task for ref or the newest entry already says this."""
    it = find_task(items, ref)
    if not it or not str(text).strip():
        return None
    cur = [x for x in (it["data"].get("steer_requests") or []) if isinstance(x, dict)]
    e = entry(text, by)
    if cur and sorted(cur, key=lambda x: str(x.get("at") or ""))[-1].get("text") == e["text"]:
        return None
    return it["id"], it["version"], {"steer_requests": cur + [e], "updated": e["at"]}


def append(ref, text, by="tm-architect", env=None, items=None):
    """Best effort: True when an entry was written. Never raises."""
    try:
        p = plan_append(items if items is not None else list_items(env), ref, text, by)
        if not p:
            return False
        # The patch rewrites the whole steer_requests list, which can pass ARG_MAX (1 MiB): stdin, never argv.
        r = _db(["update", "items", p[0], "--json", "-", "--if-version", str(p[1])], env, stdin=json.dumps(p[2]))
        if r.returncode != 0:
            print("task_steer: steering line not written for %s: %s" % (ref, (r.stderr or r.stdout).strip()[:200]),
                  file=sys.stderr)
        return r.returncode == 0
    except Exception as e:  # noqa: BLE001 - a steering hook never fails its caller
        print(f"task_steer: {type(e).__name__}: {e}", file=sys.stderr)
        return False


def main(argv=None):
    a = list(sys.argv[1:] if argv is None else argv)
    if len(a) >= 3 and a[0] == "add":
        by = a[a.index("--by") + 1] if "--by" in a and a.index("--by") + 1 < len(a) else "tm-architect"
        print("ok" if append(a[1], a[2], by) else "skipped")
    return 0


if __name__ == "__main__":
    sys.exit(main())
