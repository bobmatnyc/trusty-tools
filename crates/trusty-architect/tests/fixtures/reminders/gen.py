"""Record the footer-note cases of `il_remind.footer_line` from the freeze Python (#12294).

Why: the dashboard footer's reminder line cuts each note with `msg_limits.short` at `FOOTER_NOTE`; the Rust
`dashboard::pydb::reminders::footer_line` must give the same text for every note shape.
What: prints one JSON object per line, `{"rows": [...], "want": LINE}` or `{"rows": [...], "error": [CLASS, MSG]}`,
from the freeze scripts directory's `il_remind.footer_line`.
Usage: python3 -I gen.py <freeze scripts dir> > footer_note.jsonl
Test: `footer_line_matches_the_freeze_il_remind` (src/dashboard/pydb/reminders.rs).
"""
import json
import sys

sys.path.insert(0, sys.argv[1])
import il_remind  # noqa: E402

NOTES = [
    "x" * 70,
    "y" * 120,
    "z" * 130,
    ("word " * 30).strip(),
    "a" * 119 + " tail",
    "a" * 100 + " bbbbbbbbbbbbbbb, cccccccccccccccccccccc",
    "a" * 110 + " - " + "c" * 20,
    ("été " * 40).strip(),
    "  one\t\ttwo\n\nthree  ",
    None,
    7,
    "",
]


def case(rows):
    try:
        return {"rows": rows, "want": il_remind.footer_line(rows)}
    except KeyError as e:
        return {"rows": rows, "error": [type(e).__name__, str(e)]}


for note in NOTES:
    print(json.dumps(case([{"task": "s-T01", "n": 1, "note": note}]), ensure_ascii=False))
print(json.dumps(case([{"task": "s-T0%d" % i, "n": i, "note": "n" * (60 + i)} for i in range(7)]), ensure_ascii=False))
print(json.dumps(case([{"note": "n"}]), ensure_ascii=False))
print(json.dumps(case([{"task": "s-T01", "n": 1}]), ensure_ascii=False))
