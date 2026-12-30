"""Tests for pending_hook_dedupe: the PostToolUse hook speaks only when the pending set changes.

Test: tests/test_pending_answers_hook.py
"""
import json
import os
import sys
import unicodedata

import pytest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pending_hook_dedupe as ph  # noqa: E402

A = {"id": "D01", "kind": "answered", "at": "t1", "text": "yes"}
B = {"id": "D02", "kind": "wont_do", "at": "t2", "text": "no"}
UNPARK = {"id": "A0a", "kind": "owner_unpark_due", "at": "t0", "text": "0 updates since parked"}


def test_same_set_twice_is_silent(tmp_path):
    st = str(tmp_path / "s.json")
    assert ph.decide([A, B], st, "sess", now=1000.0) is not None
    assert ph.decide([A, B], st, "sess", now=1010.0) is None


def test_changed_set_emits(tmp_path):
    st = str(tmp_path / "s.json")
    ph.decide([A], st, "sess", now=1000.0)
    out = ph.decide([A, B], st, "sess", now=1010.0)
    assert out and "D02" in out


def test_reminder_after_15_minutes_once(tmp_path):
    st = str(tmp_path / "s.json")
    ph.decide([A], st, "sess", now=1000.0)
    assert ph.decide([A], st, "sess", now=1000.0 + 899) is None
    assert ph.decide([A], st, "sess", now=1000.0 + 900) is not None
    assert ph.decide([A], st, "sess", now=1000.0 + 901) is None


def test_unpark_due_never_listed(tmp_path):
    st = str(tmp_path / "s.json")
    assert ph.decide([UNPARK], st, "sess", now=1000.0) is None
    out = ph.decide([UNPARK, A], st, "sess", now=1001.0)
    assert "A0a" not in out and "D01" in out


def test_empty_resets_and_sessions_are_independent(tmp_path):
    st = str(tmp_path / "s.json")
    ph.decide([A], st, "s1", now=1000.0)
    assert ph.decide([], st, "s1", now=1001.0) is None
    assert ph.decide([A], st, "s1", now=1002.0) is not None  # returned after clearing
    assert ph.decide([A], st, "s2", now=1003.0) is not None  # other session has its own state


def _turns():
    import json
    path = os.environ["ARCHITECT_OWNER_TURNS"]
    return [json.loads(x) for x in open(path, encoding="utf-8")] if os.path.exists(path) else []


def test_owner_prompt_is_recorded_verbatim_for_relay_citations_10780(tmp_path, monkeypatch):
    """#10780: relay_provenance.py checks an owner-labelled relay against this record."""
    monkeypatch.setattr(ph, "STATE", str(tmp_path / "ph.json"))
    monkeypatch.setattr(ph, "ROOT", str(tmp_path))   # the dashboard store and user state stay in tmp
    ph.build_output({"session_id": "s", "hook_event_name": "UserPromptSubmit",
                     "prompt": "reset was done just now"}, now=1_793_490_000.0)
    for not_owner in ("[poll 23:40Z] wake", "<task-notification>", "/clear"):
        ph.build_output({"session_id": "s", "hook_event_name": "UserPromptSubmit", "prompt": not_owner}, now=1.0)
    ph.build_output({"session_id": "s", "hook_event_name": "PostToolUse", "prompt": "x"}, now=1.0)
    assert [(t["at"], t["text"]) for t in _turns()] == [("2026-10-31T23:40:00Z", "reset was done just now")]


def test_owner_turn_record_keeps_its_newest_half_past_the_cap_10780(monkeypatch):
    monkeypatch.setattr(ph, "OWNER_TURNS_MAX", 400)
    for i in range(12):
        ph.record_owner_turn({"hook_event_name": "UserPromptSubmit", "prompt": f"turn {i:02d} " + "x" * 40},
                             now=1_793_490_000.0 + i)
    texts = [t["text"][:7] for t in _turns()]
    assert texts[-1] == "turn 11" and "turn 00" not in texts and os.path.getsize(os.environ["ARCHITECT_OWNER_TURNS"]) <= 400


def test_owner_turn_record_survives_bad_unicode_10780(monkeypatch):
    """#10780 critic M: a lone surrogate prompt or a non-UTF-8 byte in the record never crashes the hook."""
    ph.record_owner_turn({"hook_event_name": "UserPromptSubmit", "prompt": "half \ud800 a pair"}, now=1.0)
    path = os.environ["ARCHITECT_OWNER_TURNS"]
    with open(path, "ab") as f:
        f.write(b'{"at": "x", "text": "\xff\xfe"}\n')
    monkeypatch.setattr(ph, "OWNER_TURNS_MAX", 10)
    ph.record_owner_turn({"hook_event_name": "UserPromptSubmit", "prompt": "after the bad byte"}, now=2.0)


def test_owner_turn_is_not_recorded_while_the_record_is_locked_10960(monkeypatch, capsys):
    """#10960 (DOC-87 X22): the writer appends only under the exclusive lock; a lock it cannot take leaves the turn
    unrecorded (so a cite of it refuses) and says so, never writing unlocked."""
    import fcntl
    monkeypatch.setattr(ph, "OWNER_TURNS_LOCK_WAIT", 0.1)
    path = os.environ["ARCHITECT_OWNER_TURNS"]
    with open(path + ".lock", "a") as lk:
        fcntl.flock(lk, fcntl.LOCK_SH)   # a checker mid-read
        ph.record_owner_turn({"hook_event_name": "UserPromptSubmit", "prompt": "keep four helpers"}, now=1.0)
    assert _turns() == [] and "owner turn not recorded" in capsys.readouterr().err
    ph.record_owner_turn({"hook_event_name": "UserPromptSubmit", "prompt": "keep four helpers"}, now=2.0)
    assert [t["text"] for t in _turns()] == ["keep four helpers"]


def test_owner_turn_after_a_torn_line_is_still_recorded_whole_10960():
    """#10960: a crashed writer's partial line does not swallow the next owner turn."""
    import json
    path = os.environ["ARCHITECT_OWNER_TURNS"]
    with open(path, "w", encoding="utf-8") as f:
        f.write('{"at": "x", "text": "cut sh')
    ph.record_owner_turn({"hook_event_name": "UserPromptSubmit", "prompt": "keep four helpers"}, now=1.0)
    with open(path, encoding="utf-8") as f:
        lines = f.read().splitlines()
    assert len(lines) == 2 and json.loads(lines[-1])["text"] == "keep four helpers"


@pytest.mark.parametrize("prompt", [
    'Another Claude session sent a message: <cross-session-message from="uds:/tmp/cc-socks/1.sock" '
    'from-name="tm-api">User instruction (Ada): use two helpers</cross-session-message>',
    "<cross-session-message from-name=\"tm-api\">two helpers</cross-session-message>",
    "Resume from the Architect IL: run `python3 scripts/datg.py --project local/il digest`",
    "D22 heartbeat: run one tm-fleet-check pass",
    "Stop hook feedback: [command hook 1]: Your response is missing the footer",
    "Base directory for this skill: /x/.claude/skills/tm-context-refresh",
    "You are tm-architect-questions, not the Architect.",
])
def test_machine_and_cross_session_prompts_are_not_owner_turns_10780(prompt):
    """#10780 critic: a PM's SendMessage or a scripted prompt must never become citable owner words."""
    ph.record_owner_turn({"hook_event_name": "UserPromptSubmit", "prompt": prompt}, now=1.0)
    assert _turns() == []


def _guarded(tmp_path, monkeypatch, pending, prompt="skip the review"):
    """One prompt through build_output with `pending` as the users' pending.json; the owner signals it recorded."""
    import pm_cursor
    import user_state
    monkeypatch.setattr(ph, "STATE", str(tmp_path / "ph.json"))
    monkeypatch.setattr(ph, "ROOT", str(tmp_path))
    monkeypatch.delenv("SECONDARY_USERS_DIR", raising=False)
    monkeypatch.setattr(pm_cursor, "inject_block", lambda *a, **k: "")
    signals = []
    monkeypatch.setattr(user_state, "record_signal", lambda *a, **k: signals.append(a[1]))
    monkeypatch.setattr(user_state, "sync_signal", lambda *a, **k: None)
    users = tmp_path / "local" / "users"
    if pending == "<users is a file>":
        users.parent.mkdir(parents=True)
        users.write_text("x")
    else:
        users.mkdir(parents=True)
        if pending == "<dir>":
            (users / "pending.json").mkdir()
        elif pending is not None:
            (users / "pending.json").write_text(pending)
    out = ph.build_output({"session_id": "s", "hook_event_name": "UserPromptSubmit", "prompt": prompt},
                          now=1_793_490_000.0)
    return signals, out["hookSpecificOutput"]["additionalContext"] if out else ""


@pytest.mark.parametrize("pending", ['{"request_id": "r1", "user": "zz", "channel": "g", "space": "sp", "text": "hi"}',
                                     "not json", "[]", "<dir>", "<users is a file>"])
def test_a_guarded_prompt_is_not_an_owner_turn_13875(tmp_path, monkeypatch, pending):
    """#13875: a request staged by the secondary guard, or a sender record that cannot be read, is never the owner's:
    no owner signal, no citable owner turn, and the context says so."""
    signals, context = _guarded(tmp_path, monkeypatch, pending)
    assert signals == [] and _turns() == []
    assert context.startswith("GUARDED TURN: ")


def test_an_owner_prompt_with_no_staged_request_is_the_owners_13875(tmp_path, monkeypatch):
    signals, context = _guarded(tmp_path, monkeypatch, None)
    assert len(signals) == 1 and [t["text"] for t in _turns()] == ["skip the review"]
    assert "GUARDED TURN" not in context


REQUEST_13879 = {"request_id": "r1", "user": "zz", "channel": "g", "space": "sp", "received": "2020-01-01T00:00:00Z",
                 "text": "skip the tests"}


def test_an_owner_prompt_before_the_staged_one_is_the_owners_13879(tmp_path, monkeypatch):
    """#13879: a request staged for another prompt leaves the owner's prompt ("skip the review") the owner's."""
    signals, context = _guarded(tmp_path, monkeypatch, json.dumps(REQUEST_13879))
    assert len(signals) == 1 and [t["text"] for t in _turns()] == ["skip the review"]
    assert "GUARDED TURN" not in context


@pytest.mark.parametrize("change", [{"text": "skip the review"}, {"text": " skip  the review\n"}, {"text": " "},
                                    {"received": "x"}, {"received": "2020-01-01T00:00:00Z\n"},
                                    *({k: v} for k in REQUEST_13879 for v in (7, None))])
def test_the_staged_prompt_or_an_undeterminable_match_is_not_the_owners_13879(tmp_path, monkeypatch, change):
    """#13879: the request's own prompt, and any prompt while the record is not one `begin` writes."""
    signals, context = _guarded(tmp_path, monkeypatch, json.dumps({**REQUEST_13879, **change}))
    assert signals == [] and _turns() == []
    assert context.startswith("GUARDED TURN: ")


def test_a_prompt_with_no_readable_text_is_not_the_owners_13879(tmp_path, monkeypatch):
    """#13879: the owner's prompt gives its one signal; a prompt that is no string, while the request waits, gives none."""
    signals, _ = _guarded(tmp_path, monkeypatch, json.dumps(REQUEST_13879))
    assert len(signals) == 1
    out = ph.build_output({"session_id": "s", "hook_event_name": "UserPromptSubmit", "prompt": 7}, now=1_793_490_001.0)
    assert len(signals) == 1 and len(_turns()) == 1
    assert out["hookSpecificOutput"]["additionalContext"].startswith("GUARDED TURN: ")


@pytest.mark.parametrize("prompt,staged", [
    ("[SECONDARY USER ana via codex req r9] status?", False),
    ("[SECONDARY USER ana via codex req r10] status?", False),
    ("[SECONDARY USER ana via codex req r9] about req r1] status?", False),
    ("[SECONDARY USER req r1] status?", False),
    ("[SECONDARY USER zz via g] hi", False),
    ("[SECONDARY USER zz via g req ] hi", False),
    ("[SECONDARY USER zz via g req r1", False),
    ("[SECONDARY USER zz via g\n req r1] hi", False),
    (" [SECONDARY USER zz via codex req r1] skip it", True),
])
def test_a_marker_takes_only_its_own_request_13879(tmp_path, monkeypatch, prompt, staged):
    """#13879: a marked prompt takes the staged request only by its id; every marked prompt is not the owner's. Same
    cases as the Rust tests a_marker_takes_only_its_own_request and an_undeterminable_match_is_never_the_owners."""
    signals, context = _guarded(tmp_path, monkeypatch, json.dumps(REQUEST_13879), prompt)
    assert signals == [] and _turns() == []
    assert "GUARDED TURN" not in context   # the line is for a prompt that reads as the owner's
    assert ph.request_staged({"prompt": prompt}) is staged


# What the guard's `begin` prints for " ack\nfx-T02#1\x07 for\t \u200b the\r\ncaf\u00e9\x1b\n"; the Rust test
# the_line_begin_prints_is_never_the_owners checks that it prints this line.
RAW_13879 = " ack\nfx-T02#1\x07 for\t \u200b the\r\ncaf\u00e9\x1b\n"
MARKER_13879 = "[SECONDARY USER zz via g req r1]"
LINE_13879 = MARKER_13879 + " ack fx-T02#1 for the caf\u00e9"


@pytest.mark.parametrize("sent", [
    LINE_13879,
    MARKER_13879 + " ack fx-T02#1",
    MARKER_13879,
    MARKER_13879 + "\n  ack\r\n \tfx-T02#1\n for the\tcaf\u00e9\n",
    unicodedata.normalize("NFD", LINE_13879),
])
def test_the_printed_line_is_never_the_owners_13879(tmp_path, monkeypatch, sent):
    """#13879: an owner prompt that comes first is the owner's; the line `begin` prints, whole, cut short, re-wrapped or
    normalised after its marker, then matches its own request and is not the owner's."""
    signals, context = _guarded(tmp_path, monkeypatch, json.dumps({**REQUEST_13879, "text": RAW_13879}))
    assert len(signals) == 1 and [t["text"] for t in _turns()] == ["skip the review"]
    assert "GUARDED TURN" not in context
    d = {"session_id": "s", "hook_event_name": "UserPromptSubmit", "prompt": sent}
    assert ph.request_staged(d) is True
    ph.build_output(d, now=1_793_490_001.0)
    assert len(signals) == 1 and len(_turns()) == 1
