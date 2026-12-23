"""Records the usage Fable-alert goldens for tests/usage_fable.rs (#12294 C3).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out.json>
Exports `scripts/` at the freeze commit (git archive, read-only; freeze_source.extract), imports the frozen
usage.py and runs usage_alerts(rows, NOW, "a@x") per case. `rows` are ledger rows, oldest first, built from
the defaults below with each case's overrides. `expect` is the list of [fingerprint, detail], or
{"raises": class} when the script raises. Every value is synthetic.
"""
import json
import os
import sys
from datetime import datetime, timezone

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
import usage  # noqa: E402

NOW = "2026-10-10T00:00:00Z"
RW = "2026-10-14T00:00:00Z"


def row(**kw):
    r = {"ts": "2026-10-09T23:30:00Z", "account": "a@x", "pct5h": 10, "reset5h": "2026-10-10T03:00:00Z",
         "pctwk": 50, "resetwk": RW, "weekly_models": {}, "source": "statusline-cache"}
    r.update(kw)
    return r


def cmd(fable, **kw):
    return row(ts="2026-10-09T22:00:00Z", source="usage-cmd", weekly_models={"fable": fable}, **kw)


CASES = [
    {"name": "fable-96", "rows": [cmd(96)]},
    {"name": "fable-95-exact", "rows": [cmd(95)]},
    {"name": "fable-under", "rows": [cmd(94.9)]},
    {"name": "fable-float", "rows": [cmd(97.5)]},
    {"name": "cache-row-newer-skipped", "rows": [cmd(96), row()]},
    {"name": "null-fable-skipped", "rows": [cmd(96), row(weekly_models={"fable": None, "opus": 3})]},
    {"name": "other-account-newer", "rows": [cmd(96), row(account="b@x", weekly_models={"fable": 99}), row()]},
    {"name": "reset-9-min-off", "rows": [cmd(96, resetwk="2026-10-14T00:09:00Z"), row()]},
    {"name": "reset-11-min-off", "rows": [cmd(96, resetwk="2026-10-13T23:49:00Z"), row()]},
    {"name": "newest-fable-other-window-stops", "rows": [cmd(99), cmd(96, resetwk="2026-10-07T00:00:00Z"), row()]},
    {"name": "fable-row-no-reset", "rows": [cmd(96, resetwk=None), row()]},
    {"name": "current-weekly-passed", "rows": [cmd(96, resetwk="2026-10-09T00:00:00Z")]},
    {"name": "current-no-reset", "rows": [cmd(96, resetwk=None)]},
    {"name": "with-weekly-alerts", "rows": [cmd(96, pctwk=92)]},
    {"name": "fable-true", "rows": [cmd(True)]},
    {"name": "fable-string", "rows": [cmd("96")]},
    {"name": "models-list", "rows": [cmd(96), row(weekly_models=[1])]},
    {"name": "models-empty-list", "rows": [cmd(96), row(weekly_models=[])]},
    {"name": "reset-not-iso", "rows": [cmd(96, resetwk="soon"), row()]},
]


def run(case):
    now = datetime.fromisoformat(NOW.replace("Z", "+00:00")).astimezone(timezone.utc)
    try:
        return [list(a) for a in usage.usage_alerts(case["rows"], now, "a@x")]
    except Exception as e:
        return {"raises": type(e).__name__}


cases = [dict(c, expect=run(c)) for c in CASES]
golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["usage.py"], SRC), "now": NOW, "cases": cases}
with open(OUT, "w", encoding="utf-8") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
