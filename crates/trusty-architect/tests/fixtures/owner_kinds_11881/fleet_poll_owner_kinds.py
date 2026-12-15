"""#11881 differential fixture: fleet-poll.py's six owner-kind alerts for one store.

Usage: python3 -I -B fleet_poll_owner_kinds.py <fleet-poll.py> <store root> <now epoch>

Why: tests/owner_kinds_py_diff.rs feeds the same scratch owner-queue store to the Rust
derivation (poller/owner_kinds.rs) and to these functions, and compares the rows.
What: loads fleet-poll.py by path, calls owner_feedback_alerts, owner_unpark_alerts,
owner_command_alerts, owner_interactive_alerts, owner_effort_alerts and owner_steer_alerts
with (now, store root), and prints one JSON object per alert: kind, fingerprint, detail,
display. The functions log a store read error to poll.log and return []; a logged ERROR
exits 2, so a failed read never compares as an empty match. The caller sets
SUPERVISOR_INBOX_DIR to a scratch inbox, so that log stays out of the live inbox.
Test: owner_kinds_match_fleet_poll_on_one_store (tests/owner_kinds_py_diff.rs).
"""
import importlib.util
import json
import os
import sys

FUNCTIONS = (
    "owner_feedback_alerts",
    "owner_unpark_alerts",
    "owner_command_alerts",
    "owner_interactive_alerts",
    "owner_effort_alerts",
    "owner_steer_alerts",
)
FIELDS = ("kind", "fingerprint", "detail", "display")


def main(argv):
    if len(argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    script, store, now = argv[1], argv[2], float(argv[3])
    # -I drops the script directory from sys.path; fleet-poll.py's siblings import by name.
    sys.path.insert(0, os.path.dirname(os.path.abspath(script)))
    spec = importlib.util.spec_from_file_location("fleet_poll", script)
    fp = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(fp)
    for name in FUNCTIONS:
        for a in getattr(fp, name)(now, store):
            print(json.dumps({k: a[k] for k in FIELDS}))
    if os.path.exists(fp.LOG):
        with open(fp.LOG) as f:
            log = f.read()
        if "ERROR" in log:
            print(log, file=sys.stderr)
            return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
