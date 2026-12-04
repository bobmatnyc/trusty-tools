"""#11135: Intent Ledger ids take a base-34 suffix (0-9, a-z without o and l) in the datg id regexes and allocator.

Covers the issue's closure conditions: hex-era ids still parse, allocation walks the base-34 order and wraps at zz,
o and l are never allocated and are refused in new ids, the allocator never reissues a live id, and a bad pointer
or a full space raises without moving the pointer (no silent fallback).
Test: python3 -m pytest -q tests/test_datg_ids_b34.py
"""
import os
import re
import sys

import pytest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "scripts"))
import datg  # noqa: E402
import datg_guards  # noqa: E402
import datg_read  # noqa: E402
import datg_store  # noqa: E402
import ids36  # noqa: E402
import task_tag  # noqa: E402

HEX_IDS = ["th-T01", "th-T0a", "th-Gff", "th-D7c", "th-Aa9"]
B34_IDS = ["th-T0g", "th-Tzz", "th-G0m", "th-D0p", "th-Ag7"]
LOOKALIKE_IDS = ["th-T0o", "th-Tl1", "th-G0l", "th-Do0", "th-A0O"]


def st(live=(), pointer="01", pre="T"):
    bucket = {"G": "goals", "D": "items", "A": "items", "T": "tasks"}[pre]
    s = {"code": "th", "goals": [], "items": [], "tasks": [], "next": {pre: pointer}}
    s[bucket] = [{"id": i, "status": "open"} for i in live]
    return s


def all_ids(pre="T"):
    return [f"th-{pre}{ids36.enc(n)}" for n in range(1, ids36.SPACE)]


def test_id_digit_class_is_the_ids36_class():
    assert datg_store.ID_DIGITS == ids36.DIGIT_RE == "[0-9a-km-np-z]{2}"


@pytest.mark.parametrize("full_id", HEX_IDS + B34_IDS)
def test_hex_and_base34_ids_parse(full_id):
    m = datg_store.ID_RE.match(full_id)
    assert m and m.group(1) == "th" and m.group(3) == full_id[-2:]


@pytest.mark.parametrize("full_id", LOOKALIKE_IDS)
def test_o_and_l_ids_are_rejected_by_the_id_regex(full_id):
    assert datg_store.ID_RE.match(full_id) is None


def test_a_hex_era_live_id_is_found_by_id():
    s = st(live=["th-T0a"])
    assert datg._find(s, "th-T0a")[1]["id"] == "th-T0a"


@pytest.mark.parametrize("pointer,issued,after", [
    ("0f", "0f", "0g"), ("0k", "0k", "0m"), ("0n", "0n", "0p"), ("0z", "0z", "10"), ("ff", "ff", "fg"),
    ("zy", "zy", "zz"), ("zz", "zz", "01"), ("00", "01", "02"),
])
def test_allocation_walks_base34_order_and_wraps_at_zz(pointer, issued, after):
    s = st(pointer=pointer)
    assert datg._next_id(s, "T") == f"th-T{issued}"
    assert s["next"]["T"] == after


def test_a_hex_era_pointer_reads_as_base34_and_skips_hex_era_live_ids():
    # #11135: no migration; "1a" is now 1*34+10, and the scan skips live ids of either form.
    s = st(live=["th-T1a", "th-T1b"], pointer="1a")
    assert datg._next_id(s, "T") == "th-T1c"
    assert s["next"]["T"] == "1d"


def test_a_full_cycle_issues_1155_distinct_ids_without_o_or_l_or_00():
    s = st()
    got = []
    for _ in range(ids36.SPACE - 1):
        new = datg._next_id(s, "T")
        got.append(new)
        s["tasks"].append({"id": new, "status": "open"})
    assert len(set(got)) == ids36.SPACE - 1 == 1155
    assert set(got) == set(all_ids())
    assert not any(c in "ol" for i in got for c in i[-2:]) and "th-T00" not in got


def test_never_reissues_a_live_id_and_takes_the_one_free_id():
    live = [i for i in all_ids() if i != "th-T0p"]
    s = st(live=live, pointer="g7")
    assert datg._next_id(s, "T") == "th-T0p"
    assert s["next"]["T"] == "0q"


def test_full_space_raises_and_leaves_the_pointer():
    s = st(live=all_ids(), pointer="g7")
    with pytest.raises(datg.DatgError, match="01-zz exhausted"):
        datg._next_id(s, "T")
    assert s["next"] == {"T": "g7"}


@pytest.mark.parametrize("pointer", ["0o", "l1", "0G", "1", "abc", ""])
def test_a_bad_pointer_raises_and_leaves_the_pointer(pointer):
    s = st(pointer=pointer)
    with pytest.raises(datg.DatgError, match="not two base-34 digits"):
        datg._next_id(s, "T")
    assert s["next"] == {"T": pointer}


@pytest.mark.parametrize("explicit", ["th-T0o", "th-Tl1", "th-T00", "th-G0g", "xx-T0g"])
def test_explicit_ids_with_o_l_00_or_the_wrong_kind_are_refused(explicit):
    s = st(pointer="05")
    with pytest.raises(datg.DatgError):
        datg._next_id(s, "T", explicit)
    assert s["next"] == {"T": "05"}


@pytest.mark.parametrize("explicit", ["th-T0g", "th-T0a"])
def test_explicit_base34_or_hex_ids_are_taken_unless_live(explicit):
    assert datg._next_id(st(pointer="05"), "T", explicit) == explicit
    with pytest.raises(datg.DatgError, match="collision"):
        datg._next_id(st(live=[explicit], pointer="05"), "T", explicit)


@pytest.mark.parametrize("task_id,named", [("th-T0g", True), ("th-T0a", True), ("th-T0o", False)])
def test_task_tag_il_id_takes_base34_and_refuses_o(task_id, named):
    got = task_tag.find_tasks(f"Task: {task_id}@1203 | done: x")
    assert (got == [{"kind": "il", "id": task_id, "stamp": "1203"}]) is named


@pytest.mark.parametrize("goal,task_id,ok", [
    ("th-G01", "th-T0g", True), ("th-G0m", "th-Tzz", True), ("th-G01", "th-T0b", True), ("th-Gff", "th-T0a", True),
    ("th-G0o", "th-T0b", False), ("th-G01", "th-Tl1", False), ("th-G01", "th-T0o", False),
])
def test_handback_block_takes_base34_ids_and_refuses_o_l(goal, task_id, ok):
    # #11135 (df-D5m): the il block id class is base 34 too; hex block ids still pass.
    text = f"prose\n```il\ngoal: {goal}\ntask: {task_id}@1203\ndone: wrote it\npct: 40\nnext: test\n```"
    verdict, rec = task_tag.parse_handback(text)
    assert (verdict == "ok") is ok, rec
    if ok:
        assert rec["id"] == task_id and rec["goal"] == goal
    else:
        assert "<b34x2>" in rec


@pytest.mark.parametrize("task_id,named", [("th-T0g", True), ("th-T0a", True), ("th-Tl1", False)])
def test_dispatch_card_regex_takes_base34_and_refuses_l(task_id, named):
    m = re.search(datg_guards.CARD.format(code="th"), f"Goal: th-G01\nTask: {task_id}@1203")
    assert (m is not None and m.group(1) == task_id) is named


@pytest.mark.parametrize("goal,named", [("th-G0g", True), ("th-Gff", True), ("th-G0o", False)])
def test_goal_named_takes_base34_and_refuses_o(goal, named):
    s = {"code": "th", "goals": [{"id": goal, "status": "active", "rank": 1}]}
    assert datg_read.goal_named(s, f"Goal: {goal}\nTask: th-T01@1203") is named
