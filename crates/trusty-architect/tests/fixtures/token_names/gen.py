"""Records the token_watch.session_names goldens for tests/token_names_parity.rs (#12294 C4a).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out.json>
Exports `scripts/` at the freeze commit (git archive, read-only; freeze_source.extract), imports the frozen
token_watch.py and runs session_names(dir, live=LIVE) on one fresh temp registry per case. The live tmux list
is passed in, so no tmux server is asked.

A case is `registry` (one file per entry: [sessionId, tmux field], written as `<i>.json`) and `live` (the live
tmux session names). `expect` is the sessionId -> name map Python returns. The registry `tmux` field is cut at
23 characters by the tool that writes it (architect e9549f0413); Python restores a cut name from the live list
when exactly one live session starts with it. Every value is synthetic.
"""
import json
import os
import shutil
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
import token_watch as tw  # noqa: E402

FULL = "tm-cto-launchpad-analysis"   # 25 characters
CUT = FULL[:23]                      # tm-cto-launchpad-analys, what the registry holds

CASES = [
    {"name": "cut-name-one-live-candidate", "registry": [["s1", CUT + ":@1.%1"]], "live": [FULL, "tm-other"]},
    {"name": "cut-name-no-live-candidate", "registry": [["s1", CUT + ":@1.%1"]], "live": ["tm-other"]},
    {"name": "cut-name-two-live-candidates", "registry": [["s1", CUT + ":@1.%1"]], "live": [FULL, CUT + "-2"]},
    {"name": "cut-name-empty-live-list", "registry": [["s1", CUT + ":@1.%1"]], "live": []},
    {"name": "cut-name-is-itself-live", "registry": [["s1", CUT + ":@1.%1"]], "live": [CUT, FULL]},
    {"name": "short-name-one-live-candidate", "registry": [["s1", "tm-x:@1.%1"]], "live": ["tm-xy"]},
    {"name": "exact-unknown-and-ambiguous-stay",
     "registry": [["a", "tm-x:@1.%1"], ["b", "tm-gone:@2.%2"], ["c", "tm-amb:@3.%3"]],
     "live": ["tm-x", "tm-amb-1", "tm-amb-2"]},
    {"name": "empty-name-stays-empty", "registry": [["s1", ":@1.%1"]], "live": ["tm-a"]},
    {"name": "no-colon-or-no-session-id-skipped", "registry": [["s1", "tm-a"], ["", "tm-b:@1.%1"]], "live": ["tm-a", "tm-b"]},
]

out = []
for case in CASES:
    d = tempfile.mkdtemp(prefix="token-names-")
    try:
        for i, (sid, tmux) in enumerate(case["registry"]):
            with open(os.path.join(d, "%d.json" % i), "w", encoding="utf-8") as f:
                json.dump({"sessionId": sid, "tmux": tmux}, f)
        got = tw.session_names(d, live=list(case["live"]))
    finally:
        shutil.rmtree(d)
    out.append(dict(case, expect=dict(sorted(got.items()))))

golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["token_watch.py"], SRC), "cases": out}
with open(OUT, "w", encoding="utf-8") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
