"""#14005: when GET /api/il fails, the page keeps the last good answer for up to 10 minutes, marked old; then it shows the failure.

The ilLedgers block of the shipped page runs under node with a clock and a server the test drives.
"""
import json

import pytest

from test_dashboard_goal_ledger import SRC, case, needs_node, node, page, region
from test_dashboard_live_progress import fn_src
from test_dashboard_progress import FAKE

HARNESS = r"""
Object.defineProperty(N.prototype, "textContent", { set(v) { this._t = String(v); this.children = []; }, get() { return this._t + this.children.map((c) => c.textContent).join(""); } });
const cls = (n) => ({ toggle(c, on) { const s = new Set(n.className.split(" ").filter(Boolean)); if (on) s.add(c); else s.delete(c); n.className = [...s].join(" "); }, add(c) { this.toggle(c, true); }, remove(c) { this.toggle(c, false); } });
Object.defineProperty(N.prototype, "classList", { get() { return cls(this); } });
N.prototype.querySelector = () => null;
const nodes = {}, $ = (id) => nodes[id] || (nodes[id] = new N("div"));
const listeners = {}, on = (name, f) => { listeners[name] = f; };
const document = { visibilityState: "visible", addEventListener: on, documentElement: { getAttribute: () => "architect" }, getElementById: $, createElement: (t) => new N(t), createTextNode: (t) => Object.assign(new N("#text"), { _t: t }) };
const localStorage = { getItem: () => null, setItem() {} }, handed = [];
const window = { addEventListener: on, onLedgers: (view, error) => handed.push([!!view, error]) };
let now = 0, reply = null, tick = null, clock = null;
const waiting = [];
Date.now = () => now;
const setTimeout = (f) => f(), setInterval = (f, ms) => { if (ms === 30000) tick = f; else clock = f; };
function XMLHttpRequest() { this.open = () => {}; const end = (a) => { if (a == null) return this.onerror(); this.status = a[0]; this.responseText = a[1]; this.onload(); };
  this.send = () => { if (reply === "open") waiting.push(end); else end(reply); }; }
const seen = () => ({
  sum: $("il-sum").textContent, count: $("n-il").textContent, check: $("il-check").textContent, checkBad: /bad/.test($("il-check").className),
  goalsCheck: $("goals-check").hidden, rows: $("il-rows").textContent, old: /il-old/.test($("il-rows").className), handed: handed[handed.length - 1], open: waiting.length });
const at = (minutes, answer) => { now = minutes * 60000; reply = answer; tick(); return seen(); };
/* The Mac sleeps until `minutes`; `how` is what the browser does first on waking. The new read stays open. */
const wake = (minutes, how) => { now = minutes * 60000; reply = "open"; if (how === "clock") { if (clock) clock(); } else if (how === "visibility") { if (listeners.visibilitychange) listeners.visibilitychange(); } else if (listeners.pageshow) listeners.pageshow({ persisted: true }); return seen(); };
const arrive = (i, minutes, answer) => { now = minutes * 60000; waiting[i](answer); return seen(); };
"""
BODY = {"totals": {"sessions": 1, "errors": 0, "items_open": 0, "items_answered": 0, "tasks_open": 1, "tasks_running": 0},
        "sessions": [{"session": "tm-architect", "architect": True, "project": "/work/il", "error": None, "goals": [], "items": [], "tasks": [],
                      "counts": {"tasks_open": 1, "tasks_running": 0, "items_open": 0, "items_answered": 0}, "age_s": 5}],
        "daily_check": {"status": "ok", "result": "ok", "age_s": 60, "sessions": 1}}


def scenario(steps, first=True):
    block = SRC[SRC.index("/* BEGIN ilLedgers"):SRC.index("/* END ilLedgers */")]
    block = block[block.index("(function () {"):]
    start = json.dumps([200, json.dumps(BODY)]) if first else "null"
    return node(FAKE + HARNESS + "reply = %s;\n" % start + region("dailyCheck") + block + "clock && clock(); console.log(JSON.stringify([%s]));" % steps)


def run(*steps, first=True):
    return scenario(", ".join("at(%s, %s)" % (m, json.dumps(a)) for m, a in steps), first)


GOOD = [200, json.dumps(BODY)]


@needs_node
def test_a_failed_answer_keeps_the_last_good_one_marked_old_for_ten_minutes():
    first, soon, late, gone, back = run((0, GOOD), (3, None), (10, [500, ""]), (11, None), (12, GOOD))
    assert (first["checkBad"], first["old"], first["handed"]) == (False, False, [True, ""])
    for got, minutes, why in ((soon, "3 min", "no answer"), (late, "10 min", "500")):
        assert "tm-architect" in got["rows"] and got["old"] and got["checkBad"] and not got["goalsCheck"]
        for text in (got["sum"], got["check"], got["handed"][1]):
            assert minutes in text and "GET /api/il: " + why in text, text
        assert got["handed"][0] is True and got["count"] == "!"
    assert "tm-architect" not in gone["rows"] and gone["handed"] == [False, "GET /api/il: no answer"]
    assert gone["sum"].startswith("unavailable") and "not known" in gone["check"] and gone["checkBad"]
    assert "tm-architect" in back["rows"] and (back["old"], back["checkBad"], back["count"], back["handed"]) == (False, False, "1", [True, ""])


@needs_node
def test_a_first_answer_that_fails_has_nothing_to_keep():
    got = run((1, None), first=False)[0]
    assert got["handed"] == [False, "GET /api/il: no answer"] and got["sum"].startswith("unavailable") and not got["old"]


@needs_node
def test_the_goals_say_that_they_are_old():
    view, records = case("a_")
    got = page("""const p = new N("p"); p.classList = { toggle(c, on) { p.mark = on; }, add() { p.mark = true; } };
        const $ = () => p;
        ledger = { state: "ok", view: ledger.view, error: "The last good answer is 4 min old; GET /api/il: no answer" };
        paintLedgerLine(goalsNow());
        console.log(JSON.stringify([p.hidden, p.mark, p.textContent, goalsNow().state, goalsNow().shown.length]));""", view, records)
    assert got[:2] == [False, True] and got[3:] == ["ok", 1]
    assert got[2] == "Old goal data, not current. The last good answer is 4 min old; GET /api/il: no answer."
    assert '"Old data \\u00b7 "' in fn_src(SRC, "renderGoals")


@needs_node
@pytest.mark.parametrize("how", ["clock", "visibility", "pageshow"])
def test_a_wake_marks_the_old_answer_before_the_new_read_ends(how):
    soon, = scenario('wake(3, "%s")' % how)
    assert soon["old"] and soon["checkBad"] and "3 min old" in soon["sum"] and soon["handed"][0] is True and soon["open"] == 1, soon
    late, = scenario('wake(480, "%s")' % how)
    assert "tm-architect" not in late["rows"] and late["handed"][0] is False and late["sum"].startswith("unavailable") and late["open"] == 1, late


@needs_node
@pytest.mark.parametrize("arrives, kept", [(3.5, True), (480, False)])
def test_an_answer_asked_before_a_sleep_never_looks_fresh(arrives, kept):
    _, got = scenario('at(0.5, "open"), arrive(0, %s, %s)' % (arrives, json.dumps(GOOD)))
    assert got["checkBad"] and got["handed"] != [True, ""] and got["handed"][0] is kept, got
    assert ("tm-architect" in got["rows"]) is kept and got["old"] is kept
    if kept:
        assert "3 min old" in got["sum"], got["sum"]


@needs_node
def test_a_read_from_before_the_sleep_changes_nothing_after_a_newer_answer():
    *_, failed, answered = scenario('at(0.5, "open"), wake(480, "clock"), arrive(1, 480, %s), arrive(0, 480, null), arrive(0, 480, %s)'
                                    % (json.dumps(GOOD), json.dumps([200, "{}"])))
    for got in (failed, answered):
        assert (got["old"], got["checkBad"], got["handed"]) == (False, False, [True, ""]) and "tm-architect" in got["rows"], got


@needs_node
def test_a_running_clock_and_a_hidden_page_start_no_read():
    got, = scenario('(now = 5000, reply = "open", clock(), document.visibilityState = "hidden", listeners.visibilitychange(), seen())')
    assert got["open"] == 0 and not got["old"], got


NEWER = [200, json.dumps(dict(BODY, totals=dict(BODY["totals"], sessions=7)))]


@needs_node
@pytest.mark.parametrize("failure", [None, [500, ""]])
def test_a_clock_set_back_hides_no_later_answer_or_failure(failure):
    _, answered, failed = scenario("at(70, %s), at(10, %s), at(10.5, %s)" % (json.dumps(GOOD), json.dumps(NEWER), json.dumps(failure)))
    assert (answered["count"], answered["old"], answered["handed"]) == ("7", False, [True, ""]), answered
    assert failed["old"] and failed["checkBad"] and failed["handed"][0] is True and "less than 1 min old" in failed["sum"], failed


@needs_node
def test_a_clock_set_back_leaves_the_age_unknown_and_marks_the_data_for_ten_more_minutes():
    _, back, kept, gone = scenario('(now = 4200000, reply = %s, clock(), seen()), wake(10, "clock"), at(19, null), at(21, null)'
                                   % json.dumps(GOOD))
    for got in (back, kept):
        assert got["old"] and got["checkBad"] and "of unknown age" in got["sum"] and got["handed"][0] is True, got
    assert gone["handed"][0] is False and gone["sum"].startswith("unavailable"), gone


@needs_node
def test_a_negative_age_counts_as_old():
    _, failed = scenario("at(70, %s), at(10, null)" % json.dumps(GOOD))
    *_, crossed = scenario('at(70, "open"), arrive(0, 10, %s)' % json.dumps(GOOD))
    for got in (failed, crossed):
        assert got["old"] and got["checkBad"] and "of unknown age" in got["sum"], got
