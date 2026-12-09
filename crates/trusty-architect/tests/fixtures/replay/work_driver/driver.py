"""Replay driver for work_driver.py (#12471 item e): one `step()` cycle, as `trusty-architect-tasks work-driver`.

Why: the script has no main(); the poller calls `step()` with its per-cycle inputs. The port's verb reads them from
`--cycle FILE` (JSON: panes, band, projection, multi, quiet, and il, a map of session to IL `state.json` path), takes
the skip globs and owner names from `local/rig.json` (`work_driver_skip` plus `tm-architect*`, `owner` plus
`owner_handles`), answers the box-empty probe with idle, sends nothing (a cue is logged as failed, q8) and keeps the
state and log in the trial store `local/cache/shadow`. This file is copied beside the frozen module at record time
and runs `step()` on that same surface. Before the step it sets each IL file's mtime to a fixed instant (the IL
stamp the step records), as the Rust mirror does, so a recording does not depend on when the sandbox was laid out.
examples/replay_port/tasks_w3d.rs mirrors it as `replay_port work_driver`.
Usage: driver.py [--dry-run] --cycle CYCLE
"""
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import work_driver as wd  # noqa: E402

SHADOW = os.path.join("local", "cache", "shadow")
USAGE = "usage: trusty-architect-tasks work-driver [-h] [--dry-run] --cycle CYCLE"
IL_MTIME = 1795780800
FAILED = "not sent: no sender before the poller flip (q8)"


def _usage(msg):
    print(f"{USAGE}\nwork-driver: error: {msg}", file=sys.stderr)
    return 2


def _fail(msg):
    print(f"work_driver: {msg}", file=sys.stderr)
    return 1


def _rig():
    try:
        with open(os.path.join("local", "rig.json"), encoding="utf-8") as f:
            return json.load(f)
    except FileNotFoundError:
        return {}


def main(argv):
    dry, cycle, i = False, None, 0
    while i < len(argv):
        a = argv[i]
        if a in ("-h", "--help"):
            print(USAGE)
            return 0
        if a == "--dry-run":
            dry = True
        elif a == "--cycle":
            i += 1
            if i >= len(argv) or argv[i].startswith("--"):
                return _usage("argument --cycle: expected one argument")
            cycle = argv[i]
        elif a.startswith("--cycle="):
            cycle = a[8:]
        else:
            return _usage("unrecognized arguments: " + " ".join(argv[i:]))
        i += 1
    if cycle is None:
        return _usage("the following arguments are required: --cycle")
    doc = wd._read_json(cycle, None)
    if not isinstance(doc, dict):
        return _fail(f"{cycle}: not a cycle object")
    panes = []
    for p in doc.get("panes") or []:
        ok = isinstance(p, list) and len(p) == 2 and isinstance(p[0], str)
        if not ok or not (p[1] is None or (isinstance(p[1], (int, float)) and not isinstance(p[1], bool))):
            return _fail("cycle: bad pane " + json.dumps(p, separators=(",", ":")))
        panes.append((p[0], p[1]))
    rig = _rig()
    wd.SKIP_GLOBS = tuple(rig.get("work_driver_skip") or ()) + ("tm-architect*",)
    wd.OWNER_WHO = ("owner",) + tuple(h.lower() for h in rig.get("owner_handles") or ())
    il = doc.get("il") if isinstance(doc.get("il"), dict) else {}
    for path in il.values():
        if isinstance(path, str) and os.path.exists(path):
            os.utime(path, (IL_MTIME, IL_MTIME))
    alerts = wd.step(
        time.time(), panes, doc.get("band"), doc.get("projection"),
        lambda s: wd.il_unblocked(s, lambda x: il.get(x)), lambda s, t: (False, FAILED), lambda s: True,
        SHADOW, dry_run=dry, make_alert=lambda kind, fp, detail, session: (kind, fp, detail),
        quiet=tuple(doc.get("quiet") or ()), multi=doc.get("multi"), il_stamp_fn=lambda s: wd.il_stamp(il.get(s)))
    for kind, fp, detail in alerts:
        print(f"alert {kind} {fp}: {detail}")
    return 0


os.makedirs(SHADOW, exist_ok=True)
sys.exit(main(sys.argv[1:]))
