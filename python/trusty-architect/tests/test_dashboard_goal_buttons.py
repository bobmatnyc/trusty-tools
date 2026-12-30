"""#14005: the Goals section has no rank, park or complete button; one line says that goals change in the session chat.

Why: the Architect's Intent Ledger decides a goal's rank, park and done, so a button on the page can only disagree with it.
What: goalRows() of the shipped index.html draws goals of every kind and state under node with a writable store; every button and
drag handle it draws is listed. The helpers in EARLIER are the removed ones: they are loaded only where the page still has them,
so an older page draws its buttons here and fails on them instead of on a missing name.
Test: this file.
"""
import json
import re
import shutil

import pytest

from test_dashboard_goal_ledger import ROW, SRC, node, region
from test_dashboard_live_progress import fn_src
from test_dashboard_progress import FAKE

LINE = "Goals change in the session chat"
SECTION = re.search(r'<details class="sec" id="sec-goals".*?\n  </details>', SRC, re.S).group(0)
SHOWN = ("goalRows", "renderGoal", "kindOf", "overflowControl", "removeControl", "actionMenu")
EARLIER = ("canReorder", "effRank", "gripFor", "goalParkControl", "goalDoneControl")
REMOVED = ("goal_reorders", "rank_set_by", "park_ack", "done_ack", "db.batch", "commitOrder", "commitMove", "goalParkPatch", "goalUnparkPatch",
           "goalDonePatch", "goalReopenPatch", "goalDoneOps", "optimisticRank", "optimisticGoalPark")
GOALS = [{"id": "G01", "title": "one", "kind": "directed", "rank": 1}, {"id": "G02", "title": "two", "kind": "directed", "rank": 2},
         {"id": "G03", "title": "three", "kind": "directed", "rank": 3, "status": "parked", "ledger": "ab-G03", "parked": {"until": None}},
         {"id": "G04", "title": "four", "kind": "directed", "lifecycle": "done", "done_at": "2026-01-02", "done_by": "x", "done_note": "shipped"}]


def rows(goals, kind):
    """[labels of the buttons, drag handles, text] of the rows goalRows() draws; the effort and brief controls are stubs."""
    here = [n for n in SHOWN + EARLIER if "function %s(" % n in SRC]
    return node("\n".join([
        FAKE, ROW, "function canWriteGoals() { return true; } const SESSION = false, db = {}, readOnly = false, confirmRm = new Set(), refRows = new Map(), savingOrder = false, window = { innerWidth: 900 };",
        "const optimisticRank = new Map(), optimisticKind = new Map(), goalDoneOpen = new Set(); function addText(p, t) { p.append(txt(t)); return p; }",
        *[region(n) for n in ("park", "goalPark", "goalDone", "factory")], *[fn_src(SRC, n) for n in here],
        re.search(r"^  const setAside = .*$", SRC, re.M).group(0), """
        const out = goalRows(%s, %s), all = (p) => out.flatMap((r) => r.find(p));
        console.log(JSON.stringify([all((n) => n.tagName === "button").map((n) => n.textContent), all((n) => /handle|grip/.test(n.className)).length,
          out.map((r) => r.textContent).join("|")]));""" % (json.dumps(goals), json.dumps(kind))]))


@pytest.mark.skipif(not shutil.which("node"), reason="node not installed")
@pytest.mark.parametrize("kind", ["directed", "standing", "factory"])
def test_no_goal_row_has_a_rank_park_or_complete_button(kind):
    buttons, handles, text = rows([dict(g, kind=kind) for g in GOALS], kind)
    assert buttons == ["\u22ef", "Remove\u2026"] * 3   # the menu of each goal that is not done; the done one has none
    assert handles == 0
    assert "Completed 2026-01-02 by x \u2014 shipped" in text   # when, by whom and the note stay


def test_one_line_in_the_goals_section_says_where_goals_change():
    assert SRC.count(LINE) == 1
    assert re.search(r'<p class="note" id="goals-chat">%s' % LINE, SECTION)


def test_the_code_only_those_buttons_used_is_gone():
    assert [n for n in REMOVED if n in SRC] == []
