"""Records the task_progress points-rule golden for tests/tasks_track_points.rs (#12294 C1).

Run: python3 -I -B gen_points.py <architect checkout> 2b2096bf06 > points.json
Exports scripts/ at the freeze commit (freeze_source.py), imports the frozen task_progress.py and records
input -> output of its pure functions over the case tables below: split_points, point_kind, evidence_ref,
pct_of (a raised exception is recorded by class name) and compute. Every id, ref and note is made up.
"""
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
import task_progress as tp  # noqa: E402

SPLIT = [
    None, "", "   ", "one thing", "a; b; c", "a;;  ; b.", "trailing dots...", "a. ; b..",
    "1. first 2. second 3. third", "1) a 2) b", "1. only one", "2. a 3. b", "1. a 3. b", "1. a 1. b",
    "intro 1. a 2. b", "1. a\n2. b\n3. c.", "1. 2. x", "1.a 2. b", "10. a 11. b", "01. a 02. b",
    "123. a 2. b", "1. a; x 2. b", "1. a  2. b", "١. a ٢. b", "1. a 2. b 2. c",
    "x;1. a", "1. . 2. b", "v1.2 done; 1. x 2. y", "\x1c1. a\x1c2. b", "1.  a  2)\tb  3.\nc",
    "1. a 2. b;", "1. merged 2. committed 3. owner rules 4. docs",
]

KIND = [
    "", "PR merged", "MERGED to main", "pre-merged", "change committed", "Committed and merged",
    "owner ruled", "owner answers the question", "Owner Approves", "approved by the owner",
    "approved by owner", "approved by the  owner", "the rules apply", "ruling given", "unruled", "rulesx",
    "owner answered", "owner rule", "ownerrules", "owner_rules", "owner-rules", "ruleſs", "ruleſ",
    "RULED", "commİtted", "tests pass", "Owner answer", "owner approve.",
]

EVIDENCE = [
    None, "", "done", "abc1234", "abcdef0", "abcdefa", "ABC1234", "deadbeefcafe1234",
    "a" * 39 + "1", "a" * 40 + "1", "x abc1234 y", "abc1234x", "_abc1234", "sha:abc1234.", "abc123",
    "see #123", "#", "#x", "#١٢", "run 12345", "run: #123456", "run 1234", "rerun 12345",
    "run12345", "Run 12345", "item: Ab1", "item ABCDEF", "item ABCDEFG", "item:x", "item:xy", "item 1abc",
    "itemx: ab", "item #T5b", "item: abc1234", "item Abé", "D1a", "T5b2", "B9abc", "B9abcd", "T5bX",
    "XT5b", "T٣ab", "d1a", "fixed in T5b, see #12", "#12 and abc1234", "abc1234 then #12",
    "abcdefa٣", "caféabc1234", "-abc1234-", "T5b.",
]

PCT = [
    (0, 0, 1), (0, 1, 1), (1, 0, 1), (1, 0, 2), (0, 1, 3), (1, 0, 3), (1, 1, 3), (2, 0, 3), (0, 1, 4),
    (1, 1, 4), (0, 1, 8), (0, 1, 200), (0, 1, 100), (9, 1, 10), (19, 0, 20), (18, 1, 20), (19, 1, 20),
    (1, 0, 0), (0, 0, 0), (-1, 0, 3), (1, 0, -3), (7, 0, 9), (5, 1, 7),
]

COMPUTE = [
    (None, [], {}),
    ("", [], {}),
    (" ; ; ", [], {}),
    ("a; b", [], {}),
    ("1. PR merged 2. code committed 3. owner ruled 4. docs written",
     [(1, 100.0, "pr", "#1", "MERGED"), (2, 110.0, "commit", "abc1234", ""), (3, 120.0, "owner", "T01", "")], {}),
    ("code committed; tests committed",
     [(1, 100.0, "commit", "abc1234", ""), (2, 105.0, "commit", "abc1234", "")], {}),
    ("pr merged; other merged",
     [(1, 100.0, "pr", "#1", "OPEN"), (2, 101.0, "pr", "#2", "merged"), (3, 102.0, "pr", "#3", None)], {}),
    ("one; two; three",
     [(1, 250.0, "commit", "abc1234", "")], {1: (200.0, "sha abc1234"), 2: (150.0, "no ref"), 5: (300.0, "#9")}),
    ("one; two",
     [(1, 150.0, "commit", "abc1234", "")], {1: (200.0, "run 123456")}),
    ("merged; tests",
     [(1, 300.0, "pr", "#4", "MERGED")], {1: (200.0, "#4"), 2: (210.0, "item: Ab1")}),
    ("merged; committed",
     [(1, 100.0, "pr", "#4", "MERGED"), (2, 120.0, "commit", "abc1234", "")], {}),
    ("x; y",
     [(1, 50.0, "ledger", "row", ""), (2, 40.0, "message", "m", "")], {}),
    ("x; y",
     [], {1: (0.0, "T5b"), 2: (0.0, "none")}),
    ("first merged; second merged",
     [(1, 10.0, "pr", "#1", "MERGED"), (2, 20.0, "pr", "#2", "MERGED"), (3, 30.0, "pr", "#3", "MERGED")], {}),
    ("1. merged 2. committed 3. owner answers 4. ruled 5. owner approves 6. tested",
     [(5, 10.0, "owner", "D1", ""), (6, 11.0, "owner", "D2", ""), (7, 12.0, "owner", "D1", ""),
      (8, 13.0, "commit", "c1", ""), (9, 14.0, "pr", "#9", "MERGED")], {6: (9.0, "deadbee1")}),
    ("a; b; c",
     [(1, 5.0, "owner", "X", "")], {3: (4.0, "abcdef0")}),
    ("only owner rules",
     [(1, 5.0, "owner", "X", ""), (1, 6.0, "commit", "Y", "")], {}),
    ("a",
     [(1, 7.0, "ledger", "r", "")], {1: (7.0, "#1")}),
]


def guard(f, *a):
    try:
        return {"out": f(*a)}
    except Exception as e:  # noqa: BLE001  the class is the recorded result
        return {"error": type(e).__name__}


def compute_case(done_when, events, ticks):
    out = tp.compute(done_when, events, ticks)
    return {"done_when": done_when, "events": [list(e) for e in events],
            "ticks": [[k, v[0], v[1]] for k, v in ticks.items()], "out": out}


print(json.dumps({
    "source": freeze_source.source(CHECKOUT, FREEZE, ["task_progress.py"], SRC),
    "cap": tp.CAP,
    "split_points": [{"in": s, "out": tp.split_points(s)} for s in SPLIT],
    "point_kind": [{"in": s, "out": tp.point_kind(s)} for s in KIND],
    "evidence_ref": [{"in": s, "out": tp.evidence_ref(s)} for s in EVIDENCE],
    "pct_of": [{"in": list(a), **guard(tp.pct_of, *a)} for a in PCT],
    "compute": [compute_case(*c) for c in COMPUTE],
}, indent=1, ensure_ascii=False))
