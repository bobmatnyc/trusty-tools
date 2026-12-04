"""Records the input-state goldens for tests/input_state_turn_parity.rs (#12433).

Usage: python3 -I gen.py <architect checkout> <freeze sha> > golden.json

Why: per #12433, the Architect checkout is the truth for
input-state.py, and a pane showing a running turn reads `busy`, never idle.
The checkout's input-state.py and scripts/testdata/input_*.raw are the same blobs
as at the P2 freeze, so the golden names the freeze and records that the checkout
HEAD holds the same blobs (`checkout`).
What: exports `scripts/` at the freeze, loads its input-state.py, and for each
synthetic capture records `classify`, `classify_turn` and the
CLI's line (`input-state.py =tm-fixture:` against a stub tmux that prints the
capture). Cases: the four scripts/testdata captures (already scrubbed: owner/project,
@acct, tm-fixture), the scripts' own `with_box` variants from
test_input_state_busy.py, an `esc to interrupt` footer, a stale spinner in
scrollback, and the session goldens' relaunch screens (`rel_busy_box`,
`rel_plain`) and turn screens, built as tests/fixtures/session/gen.py builds them.
"""
import importlib.util
import json
import os
import re
import stat
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SCRIPTS = freeze_source.extract(CHECKOUT, FREEZE)
_spec = importlib.util.spec_from_file_location("input_state", os.path.join(SCRIPTS, "input-state.py"))
IS = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(IS)

RAW = ["input_busy_empty.raw", "input_idle_empty.raw", "input_idle_suggestion.raw",
       "input_waiting_agents_empty.raw"]


def raw(name):
    with open(os.path.join(SCRIPTS, "testdata", name), encoding="utf-8") as f:
        return f.read()


def with_box(capture, text="", dim=False):
    """test_input_state_busy.py's with_box: replace the ❯ row's content; dim draws SGR 2."""
    body = f"\x1b[2m{text}\x1b[22m" if dim else text
    return re.sub(r"(?m)^(.*❯\xa0).*$", lambda m: m.group(1) + body, capture)


# tests/fixtures/session/gen.py: the control stub's screen (RULE is 40 rules) and the turn screen.
CRULE = "─" * 40


def control_screen(lines, box=""):
    return "\n".join(list(lines) + [CRULE, "❯ " + box, CRULE, "  ? for shortcuts"]) + "\n"


def turn_screen(above, box="", footer="  ? for shortcuts"):
    return "\n".join(["Earlier output", ""] + above + [CRULE, "❯ " + box, CRULE, footer]) + "\n"


BUSY, IDLE, SUGG, WAITING = (raw(n) for n in RAW)
POLL = "[poll12:00Z] 3 new alerts -> /tmp/alerts.jsonl"
CASES = [
    ("busy_empty", BUSY),
    ("busy_suggestion", with_box(BUSY, "run the gate", dim=True)),
    ("busy_typed", with_box(BUSY, "my half-written draft")),
    ("busy_poll_line", with_box(BUSY, POLL)),
    ("idle_empty", IDLE),
    ("idle_suggestion", with_box(IDLE, "run the gate", dim=True)),
    ("idle_suggestion_raw", SUGG),
    ("idle_typed", with_box(IDLE, "my half-written draft")),
    ("waiting_agents_empty", WAITING),
    ("esc_to_interrupt_footer", IDLE + "  esc to interrupt\n"),
    ("stale_spinner_in_scrollback", BUSY.split("\n", 1)[0] + "\n\n" + IDLE),
    ("rel_busy_box", control_screen(["✶ Thinking… (3s · ↓ 10 tokens)"])),
    ("rel_plain", control_screen(["Done."])),
    ("rel_suggestion_box", control_screen(["Done."], "\x1b[2mrun the tests\x1b[0m")),
    ("turn_spinner", turn_screen(["✶ Thinking… (3s · ↓ 10 tokens)"])),
    ("turn_idle", turn_screen(["✻ Worked for 3s"])),
    ("turn_esc_to_interrupt", turn_screen(["✶ Thinking… (3s · esc to interrupt)"])),
    ("turn_spinner_typed", turn_screen(["✶ Thinking… (3s · ↓ 10 tokens)"], "a draft")),
    ("no_prompt", "plain output\n"),
]


def cli_line(capture):
    """input-state.py's stdout for one target, run as a file against a stub tmux."""
    d = tempfile.mkdtemp()
    with open(os.path.join(d, "cap.txt"), "w", encoding="utf-8") as f:
        f.write(capture)
    tmux = os.path.join(d, "tmux")
    with open(tmux, "w") as f:
        f.write(f'#!/bin/sh\ncat "{d}/cap.txt"\n')
    os.chmod(tmux, os.stat(tmux).st_mode | stat.S_IEXEC)
    env = {"PATH": d + os.pathsep + "/usr/bin:/bin", "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8"}
    p = subprocess.run([sys.executable, "-I", os.path.join(SCRIPTS, "input-state.py"), "=tm-fixture:"],
                       capture_output=True, text=True, env=env, check=True)
    return p.stdout


cases = []
for name, cap in CASES:
    cases.append({"name": name, "capture": cap, "classify": list(IS.classify(cap)),
                  "classify_turn": list(IS.classify_turn(cap)), "cli": cli_line(cap)})

ran = ["input-state.py"] + ["testdata/" + n for n in RAW]
src = freeze_source.source(CHECKOUT, FREEZE, ran, SCRIPTS)
git = lambda *a: subprocess.run(["git", "-C", CHECKOUT, *a], check=True, capture_output=True,
                                text=True).stdout.strip()
head = git("rev-parse", "HEAD")
same = all(git("rev-parse", f"HEAD:scripts/{n}") == b for n, b in src["scripts"].items())
json.dump({"source": src, "checkout": {"head": head, "same_blobs": same}, "cases": cases},
          sys.stdout, ensure_ascii=False, indent=1)
sys.stdout.write("\n")
