"""Records the technical-level hook goldens from the bundled scripts (#12291).

Run: python3 -I gen_level_bundled.py <trusty-tools checkout> <bundled commit> > golden_level_bundled.json
Why: the bundled python/trusty-architect/scripts is the truth (#12433); the hook's level line was ported from the
Architect checkout, which labels it differently.
What: exports the bundled scripts at <bundled commit> (freeze_source.extract_bundled) and records, in process on a
fixed clock, technical_level.line() for each level and a few values outside LEVELS (`line`), and
pending_hook_dedupe.level_line() on the throttle cases gen_w3c2.py recorded before (`level`): the return and the
state file after. No owner name, path or live file is read or written.
"""
import json
import os
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

TOOLS, BUNDLED = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract_bundled(TOOLS, BUNDLED)
sys.path.insert(0, SRC)
import pending_hook_dedupe as PHD  # noqa: E402
import technical_level  # noqa: E402

NOW = 1790000000.5
W = tempfile.mkdtemp()


def level_case(name, state, level):
    p = os.path.join(W, "st-" + name + ".json")
    if state is not None:
        with open(p, "w", encoding="utf-8") as f:
            f.write(json.dumps(state))
    try:
        r = {"ret": PHD.level_line(p, "s1", level, NOW)}
    except Exception as e:  # noqa: BLE001
        r = {"raises": type(e).__name__}
    after = None
    if os.path.exists(p):
        with open(p, encoding="utf-8") as f:
            after = f.read()
    r.update({"name": name, "state": None if state is None else json.dumps(state), "after": after,
              "args": {"level": level}})
    return r


def main():
    lines = [{"level": v, "line": technical_level.line(v)}
             for v in list(technical_level.LEVELS) + ["", "wizard", "PM"]]
    level = [
        level_case("level-first", None, "engineer"),
        level_case("level-unknown", None, "wizard"),
        level_case("level-repeat", {"s1": {"fp": "x", "tl": "cto", "tl_last": NOW - 5}}, "cto"),
        level_case("level-after", {"s1": {"tl": "cto", "tl_last": NOW - 901, "us": "a"}}, "cto"),
        level_case("level-change", {"s1": {"tl": "pm", "tl_last": NOW - 5}}, "cto"),
    ]
    src = freeze_source.bundled_source(TOOLS, BUNDLED, ["pending_hook_dedupe.py", "technical_level.py"])
    json.dump({"bundled_source": src, "now": NOW, "line": lines, "level": level}, sys.stdout, indent=1,
              ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(W, ignore_errors=True)


main()
