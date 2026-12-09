"""Tests for the `busy` state of scripts/input-state.py (#13061).

A box that is empty or shows a dim suggestion while a turn runs reads `busy`:
text typed then queues instead of submitting, so relay.sh waits. Captured panes
live in tests/fixtures/input_state_busy/; the CLI test puts a stub `tmux` first
on PATH, so no tmux server is reached."""
import importlib.util
import os
import re
import subprocess
import sys

import pytest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "scripts", "input-state.py")
FIXTURES = os.path.join(HERE, "fixtures", "input_state_busy")

spec = importlib.util.spec_from_file_location("input_state_busy_under_test", SCRIPT)
input_state = importlib.util.module_from_spec(spec)
spec.loader.exec_module(input_state)


def pane(name):
    with open(os.path.join(FIXTURES, name), encoding="utf-8") as f:
        return f.read()


@pytest.mark.parametrize("fixture,state", [
    ("spinner-empty-box.txt", "busy"),         # "<glyph> Verb… (6s · …)" above the box
    ("esc-to-interrupt.txt", "busy"),          # the older Claude Code footer
    ("finished-turn.txt", "empty"),            # "✻ Worked for 3m": no "…", the turn is over
    ("waiting-for-agents.txt", "empty"),       # background agents never make a turn running
    ("spinner-typed-draft.txt", "typed"),      # a draft stays typed, never busy
])
def test_classify_turn_reads_busy_only_for_a_running_turn_over_an_open_box(fixture, state):
    assert input_state.classify_turn(pane(fixture))[0] == state


def test_classify_turn_reads_a_dim_suggestion_during_a_turn_as_busy():
    capture = re.sub(r"^❯ ?$", "❯ \x1b[2mmerge it now\x1b[0m", pane("spinner-empty-box.txt"), flags=re.M)
    assert input_state.classify(capture)[0] == "suggestion"
    assert input_state.classify_turn(capture) == ("busy", "merge it now")


def test_classify_keeps_its_box_only_contract_for_fleet_classify():
    # fleet-classify.py imports `classify`; the turn check lives only in `classify_turn`.
    assert input_state.classify(pane("spinner-empty-box.txt"))[0] == "empty"


def test_a_real_finished_turn_capture_is_not_busy():
    path = os.path.join(HERE, "fixtures", "turn_active", "architect-pane-10579.txt")
    with open(path, encoding="utf-8") as f:
        assert input_state.classify_turn(f.read())[0] != "busy"


@pytest.mark.parametrize("fixture,line", [
    ("spinner-empty-box.txt", "=tm-api: busy | "),
    ("finished-turn.txt", "=tm-api: empty | "),
])
def test_cli_prints_busy_for_a_running_turn(tmp_path, fixture, line):
    (tmp_path / "capture").write_text(pane(fixture), encoding="utf-8")
    tmux = tmp_path / "tmux"
    tmux.write_text(f'#!/bin/sh\ncat "{tmp_path / "capture"}"\n')
    tmux.chmod(0o755)
    env = {k: v for k, v in os.environ.items() if k != "TMUX_SOCKET"}
    env["PATH"] = f"{tmp_path}:{env.get('PATH', '')}"
    out = subprocess.run([sys.executable, SCRIPT, "=tm-api:"], env=env,
                         capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out
    assert out.stdout == line + "\n", out
