"""Goldens for the W3d2 task_tag remainder (#12293): parse_pulse, has_task, strip_tags, relay_check.

#12897: no text exempts a relay (the voice marker and `URGENT` scans are gone); a sixth relay field is `--owner`. Only a
ledger id (`ar-Ter@1207`, `rv-T1w`) passes; `T93` and `ti-G01` do not. The compliance log goes to a temp inbox.
Usage: python3 -I -B gen_tag.py <architect>/scripts > tag.json
"""
import json
import os
import re
import sys
import tempfile

sys.path.insert(0, sys.argv[1])
import task_tag as tt  # noqa: E402

PULSES = [
    "", "   \n\t", "no tag here", "Task: zyx-T0b@1120", "Task: zyx-T0b", "Task: T93", "Task: T9", "Task: T93abc",
    "Task: T93ab", "Task: T93 | done: wrote it | est: 2h | remaining: tests | pct: 40",
    "Task: T93 | done: wrote it | pct: 140%", "Task: T93 | pct: 1234", "Task: T93 | est: 1h | done: x",
    "Task: T93 | done: a  | est: b", "Task: T93 | done:  | est: b", "Task: T93 | done: a| est: b",
    "Task: zyx-T0b@1120 | done: " + "x" * 200, "Task: zyx-T0b@1120 | done: " + "x" * 201,
    "Task: T93 | est: " + "y" * 61, "body\nTask: T93 | done: x\nmore text", "body\n  Task: T93 done\nafter",
    "prose\n\nTask: zyx-T0b@1120 | pct: 50   \n\n", "Task:  T93", "Task: T93 |pct: 5", "Task: T93 | pct: ٥٠",
    "Task: zyx-T0b@١١٢٠ | pct: 7", "Task: zyx-T0b@112 | pct: 7", "Task: zyx-T0l@1120", "Task: T93 | pct: 5%%",
    "Task: T93 | remaining: r | pct: 0", "Task: ab-T00@0101", "Task: abcdefghi-T00@0101", "Task: T93 | done: a:b c",
]
LOOSE = ["Task: T93", "xTask: T93", "-Task: T93", "Task:\tzyx-T0b@1120.", "Task: T93@x", "Task: zyx-T0b-", "see Task: T9a, ok", ""]
STRIP = ["a\nTask: T93\nb", "Task: T93 | done: x | pct: 5\n keep", "Task: T93 please do it", "  Task: zyx-T0b@1120 |  est:  2h  ",
         "Task: zyx-T0b@12 | pct: 5", "Task: T93 |Done: x", "Task: T93|x:", "line\r\nTask: T93\r\nend", ""]
RELAYS = [
    ["Task: T93 go", "task-assign", False, False, "tm-a"],
    ["go do it", "task-assign", False, False, "tm-a"],
    ["go do it", "task-assign", True, False, "tm-a"],
    ["  URGENT go", "task-assign", False, False, "tm-a"],
    ["[Owner via Codex 12:00] go", "task-assign", False, False, "tm-a"],
    ["[Owner Name. via Codex] go", "task-assign", False, False, "tm-a"],
    ["[1x via Codex] go", "task-assign", False, False, "tm-b"],
    ["[Other via Codex] go", "task-assign", False, False, "tm-b"],
    ["see [Owner via Codex", "task-assign", False, False, "tm-b"],
    ["go do it", "status", False, False, "tm-a"],
    ["go do it", "task-assign", False, True, "tm-a"],
    ["go été", "task-assign", False, False, "tm-é"],
    ["Task: ar-Ter@1207 go", "task-assign", False, False, "tm-a"],
    ["go. Task: rv-T1w", "task-assign", False, False, "tm-a"],
    ["Task: ti-G01 go", "task-assign", False, False, "tm-c"],
    ["go do it", "task-assign", False, False, "tm-a", True],
]

with tempfile.TemporaryDirectory() as inbox:
    os.environ["ARCHITECT_INBOX_DIR"] = inbox
    os.environ.pop("TASK_TAG_MODE", None)
    out = {"pulse": [], "loose": [[t, tt.has_task(t)] for t in LOOSE], "strip": [[t, tt.strip_tags(t)] for t in STRIP], "relay": []}
    for t in PULSES:
        kind, tag = tt.parse_pulse(t)
        out["pulse"].append([t, kind, tag])
    for mode in ("warn", "refuse"):
        for r in RELAYS:
            out["relay"].append([mode, r, list(tt.relay_check(*r[:5], mode_override=mode, owner=r[5:] == [True]))])
    lines = open(os.path.join(inbox, "task-compliance.jsonl"), encoding="utf-8").read().splitlines()
    out["log"] = [re.sub(r'"ts": "[^"]*"', '"ts": "<TS>"', ln) for ln in lines]
print(json.dumps(out, indent=1))
