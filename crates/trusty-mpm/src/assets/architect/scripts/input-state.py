#!/usr/bin/env python3
"""Classify a Claude Code pane's input box as empty, suggestion, busy, or typed.

Why: Claude Code renders an auto-generated next-prompt suggestion as dim text
(SGR 2). A plain capture shows it exactly like text a human typed, and the
Architect must never submit or overwrite a real draft. Text typed while a turn
runs queues instead of submitting, so a sender must wait (#13061).
What: for each pane id argument, prints "<pane> <state> | <text>", the state
from `classify_turn`. `classify(capture)` is the importable box-only classifier
(scripts/fleet-poll.py uses it); `classify_turn(capture)` is `classify` plus
"busy": a turn is running and the box is empty or a dim suggestion.
Test: tests/test_input_state_busy.py (`test_classify_turn_reads_busy_only_for_a_running_turn_over_an_open_box`,
`test_cli_prints_busy_for_a_running_turn`, captures in tests/fixtures/input_state_busy/);
tests/test_fleet_poll.py covers `classify` with fixture captures.
Usage: scripts/input-state.py %261 %265 ...
"""
import os
import re
import subprocess
import sys

# Fleet tmux socket. Empty means tmux's own default resolution ($TMUX inside a
# session, else /tmp/tmux-<uid>/default).
SOCKET = os.environ.get("TMUX_SOCKET", "")
PROMPT = "❯"  # the ❯ glyph Claude Code draws at the input line
SGR = re.compile(r"\x1b\[[0-9;]*m")


def classify(capture):
    """Return (state, text) for a capture taken with escape codes (-e).

    state is "no-prompt", "empty", "suggestion" (dim SGR 2) or "typed"; text is
    the input line with escapes removed. The last ❯ line is the input box.
    """
    lines = [l for l in capture.splitlines() if PROMPT in l]
    if not lines:
        return "no-prompt", ""
    raw = lines[-1].split(PROMPT, 1)[1]
    text = SGR.sub("", raw).strip()
    if not text:
        return "empty", text
    if "\x1b[2m" in raw:
        return "suggestion", text
    return "typed", text


# #13061: a running turn. The status line above the box is "<glyph> Verb… (6s · ↓ 436 tokens)";
# older Claude Code versions print "esc to interrupt". A finished turn reads "✻ Worked for 3m",
# and "Waiting for N background agents" has no "…"; neither is busy.
STATUS_GLYPH = re.compile(r"^[·✢✳✶✻✽*∗] ")


def turn_running(capture):
    """True when a turn is running above the last input box.

    The status line is the nearest column-0 row above the box, past blank
    rows, indented rows (the "⎿ Tip" line) and rule rows.
    """
    plain = [SGR.sub("", l) for l in capture.splitlines()]
    idx = [i for i, l in enumerate(plain) if PROMPT in l]
    if not idx:
        return False
    if any("esc to interrupt" in l for l in plain[idx[-1]:]):
        return True
    for l in reversed(plain[:idx[-1]]):
        if not l.strip() or l[0].isspace() or "─" in l:
            continue
        return bool(STATUS_GLYPH.match(l)) and "…" in l
    return False


def classify_turn(capture):
    """Like `classify`, but "empty" and "suggestion" read "busy" while a turn runs.

    "typed" keeps its state: typed text must never be overwritten.
    """
    state, text = classify(capture)
    if state in ("empty", "suggestion") and turn_running(capture):
        return "busy", text
    return state, text


def main(panes):
    for pane in panes:
        try:
            out = subprocess.run(
                ["tmux", *(["-S", SOCKET] if SOCKET else []),
                 "capture-pane", "-t", pane, "-p", "-e"],
                capture_output=True, text=True, check=True,
            ).stdout
        except subprocess.CalledProcessError:
            print(f"{pane} missing |")
            continue
        state, text = classify_turn(out)   # #13061: busy while a turn runs
        if state == "no-prompt":
            print(f"{pane} no-prompt |")
            continue
        print(f"{pane} {state} | {text[:100]}")


if __name__ == "__main__":
    main(sys.argv[1:])
