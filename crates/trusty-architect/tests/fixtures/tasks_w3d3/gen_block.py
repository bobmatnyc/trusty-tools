"""Goldens for the W3d3 il block port (#12471 item b): _secret_shape, find_block, parse_block, parse_handback.

Runs the bundled task_tag.py and dashboard_mask.py on synthetic inputs. Every input is stored as a list of
fragments the test joins, so no fixture line holds a whole token-shaped string for a credential scanner to flag.
Usage: python3 -I -B gen_block.py <repo>/python/trusty-architect/scripts > block.json
"""
import json
import sys

sys.path.insert(0, sys.argv[1])
import task_tag as tt  # noqa: E402

X12, X16, X35 = "x" * 12, "X" * 16, "y" * 35

# Each shape case: fragments of one block value. Boundaries: \b is Unicode (a letter before the token blocks it),
# the api-key lookbehind is ASCII (an accented letter before sk- does not block it), and each length floor.
SHAPES = [
    ["plain prose about a bearer token"], ["cargo test -p trusty-secrets"],
    ["gh", "p_", X12], ["gh", "p_", "x" * 11], ["agh", "p_", X12], ["é", "gh", "p_", X12], ["-gh", "o_", X12],
    ["git", "hub_pat_", X12], ["gh", "x_", X12],
    ["s", "k-", X12], ["s", "k-", "x" * 11], ["as", "k-", X12], ["és", "k-", X12], ["_s", "k-", X12], ["-s", "k-", X12],
    ["AK", "IA", X12], ["xAK", "IA", X12], ["AS", "IA", X16], ["AS", "IA", X16, "Z"], ["AS", "IA", X16, "é"],
    ["AS", "IA", X16, "-"], ["AS", "IA", "x" * 16],
    ["AI", "za", X35], ["AI", "za", "y" * 34], ["(AI", "za", X35, ")"],
    ["xo", "xb-", "1"], ["xo", "xz-", "1"], ["xa", "pp-", "a-b"], ["xo", "xp-"], ["éxo", "xb-1"],
    ["ey", "J", "abc.def.", "g"], ["ey", "J", "abc.def"], ["ey", "J.def.g"], ["xey", "J", "abc.def.g"], ["ey", "Jabc..g"],
    ["https", "://us", "er:p", "w@host"], ["https", "://us", "er@host"], ["x.y", "://u", ":p@h"], ["h", "://u:@h"],
    ["https", "://", "u" * 257, ":p@h"], ["a" * 32, "://u:p@h"], ["a" * 31, "://u:p@h"], ["ftp", "://u/v:p@h"],
    ["-----BEG", "IN RSA PRIV", "ATE KEY-----"], ["-----E", "ND CERT-----"], ["-----BEG", "IN rsa-----"],
    ["-----BEG", "IN -----"], ["-----BEG", "IN ", "A" * 61, "-----"], ["-----BEG", "IN ", "A" * 60, "-----"],
]

GOOD = ["goal: zyx-G01", "task: zyx-T0b@1120", "done: wrote the parser", "pct: 40", "next: run the gate"]


def blk(lines, fence="```"):
    close = fence[0] * len(fence)
    return [fence + "il\n" + "\n".join(lines) + "\n" + close]


BLOCKS = [
    ["no block here"],
    blk(GOOD),
    blk(GOOD + ["est: 2h", "remaining: tests", "open: zyx-D01 zyx-A0f", "evidence: run 1", "evidence: run 2",
                "error: none seen", "feedback: fine"]),
    blk(["", "goal: zyx-G01", "   ", "task: zyx-T0b@1120", "done: d", "pct: 100", "next: n"]),
    blk(GOOD, "~~~~"), ["````  il\t\n" + "\n".join(GOOD) + "\n`````\n"], ["```il\n" + "\n".join(GOOD) + "\n~~~\n"],
    ["```il\n" + "\n".join(GOOD)], blk(GOOD) + ["\n```il\nx\n```"], blk(GOOD) + ["\n```il\nx"],
    ["``` il x\n" + "\n".join(GOOD) + "\n```"],
    blk(GOOD[:4]), blk(GOOD[1:]), blk(GOOD + ["goal: zyx-G02"]), blk(GOOD + ["colour: red"]),
    blk(GOOD + ["Est: 2h"]), blk(GOOD + ["est:2h"]), blk(GOOD + ["est:"]), blk(GOOD + ["est: a\tb"]),
    blk(GOOD + ["est: a\x1bb"]), blk(GOOD + ["est: a\x85b"]), blk(GOOD[:4] + ["next: " + "n" * 235]), blk(GOOD[:4] + ["next: " + "n" * 234]),
    blk(GOOD[:2] + ["done: " + "d" * 201] + GOOD[3:]), blk(GOOD[:2] + ["done: " + "d" * 200] + GOOD[3:]),
    blk(["goal: zyx-T01"] + GOOD[1:]), blk(["goal: z-G01"] + GOOD[1:]), blk(["goal: zyxabcdef-G01"] + GOOD[1:]),
    blk(["goal: zyx-G0o"] + GOOD[1:]), blk(["goal: Zyx-G01"] + GOOD[1:]), blk(["goal: 9yx-G01"] + GOOD[1:]),
    # #11135: base-34 block ids are taken (0g, zz); o and l stay refused.
    blk(["goal: zyx-G0g"] + GOOD[1:]), blk(GOOD[:1] + ["task: zyx-Tzz@1120"] + GOOD[2:]),
    blk(["goal: zyx-Gl1"] + GOOD[1:]), blk(GOOD + ["open: zyx-D0m zyx-A0o"]),
    blk(GOOD[:1] + ["task: zyx-T0b"] + GOOD[2:]), blk(GOOD[:1] + ["task: zyx-T0b@112"] + GOOD[2:]),
    blk(GOOD[:1] + ["task: zyx-T0b@١١٢٠"] + GOOD[2:]), blk(GOOD[:1] + ["task: zyx-G0b@1120"] + GOOD[2:]),
    blk(GOOD[:1] + ["task: zyx-T0b@1120@1"] + GOOD[2:]),
    blk(GOOD[:3] + ["pct: 101"] + GOOD[4:]), blk(GOOD[:3] + ["pct: 007"] + GOOD[4:]),
    blk(GOOD[:3] + ["pct: ٥٠"] + GOOD[4:]), blk(GOOD[:3] + ["pct: 40%"] + GOOD[4:]),
    blk(GOOD + ["open: zyx-D01 zyx-T02"]), blk(GOOD + ["open: zyx-D01　zyx-A02"]),
    blk(GOOD + ["new: D pick a store | opts: sqlite*; files"]), blk(GOOD + ["new: A fix it"]),
    blk(GOOD + ["new: D pick | decided: sqlite @ ruling 1 ", "new: A follow up"]),
    blk(GOOD + ["new: D pick | opts: a*; b*"]), blk(GOOD + ["new: D pick | opts: a; ; b"]),
    blk(GOOD + ["new: D pick | opts: a; *"]), blk(GOOD + ["new: X pick"]), blk(GOOD + ["new: D a|b"]),
    blk(GOOD + ["new: D pick | opts: "]), blk(GOOD + ["new: D pick | other: x"]),
    blk(GOOD + ["new: D pick | opts: a **; b  *"]), blk(GOOD + ["new: D  spaced title  | opts: a"]),
    blk(GOOD + ["new: D pick | opts: x | decided: y"]),
    ["```il\n" + "\n".join(GOOD) + "\nevidence: see gh", "p_" + X12 + "\n```"],
    ["```il\n" + "\n".join(GOOD[:4]) + "\nnext: see -----BEG", "IN KEY-----\n```"],
    ["```il\n" + "\n".join(GOOD) + "\nevidence: https://u", ":p@h\n```"],
]
HANDBACK = [
    ["prose\nTask: T93 | pct: 40"], ["prose\n" + blk(GOOD)[0] + "\nTask: T93 | pct: 40"],
    ["```il\nunclosed\nTask: T93 | pct: 40"], [""], ["Task: T93 | pct: 40\nlater"],
    ["prose\n" + blk(GOOD[:1] + ["task: zyx-T0g@1120"] + GOOD[2:])[0]],   # #11135: a base-34 task id
]


def out(r):
    return [r[0], r[1]]


cases = {
    "shapes": [[p, tt._secret_shape("".join(p))] for p in SHAPES],
    "find": [[p, list(tt.find_block("".join(p)))] for p in BLOCKS],
    "blocks": [[p, out(tt.parse_block("".join(p)))] for p in BLOCKS],
    "handback": [[p, out(tt.parse_handback("".join(p)))] for p in HANDBACK + BLOCKS[:3]],
}
print(json.dumps(cases, indent=1, ensure_ascii=True))
