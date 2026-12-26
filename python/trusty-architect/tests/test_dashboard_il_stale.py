"""#14005: when GET /api/il fails, the page keeps the last good answer for up to 10 minutes, marked old; then it shows the failure.

The ilLedgers block of the shipped page runs under node with a clock and a server the test drives.
"""
import json

from test_dashboard_goal_ledger import SRC, case, needs_node, node, page, region
from test_dashboard_live_progress import fn_src
from test_dashboard_progress import FAKE

HARNESS = r"""
Object.defineProperty(N.prototype, "textContent", { set(v) { this._t = String(v); this.children = []; }, get() { return this._t + this.children.map((c) => c.textContent).join(""); } });
const cls = (n) => ({ toggle(c, on) { const s = new Set(n.className.split(" ").filter(Boolean)); if (on) s.add(c); else s.delete(c); n.className = [...s].join(" "); }, add(c) { this.toggle(c, true); }, remove(c) { this.toggle(c, false); } });
Object.defineProperty(N.prototype, "classList", { get() { return cls(this); } });
N.prototype.querySelector = () => null;
const nodes = {}, $ = (id) => nodes[id] || (nodes[id] = new N("div"));
const document = { documentElement: { getAttribute: () => "architect" }, getElementById: $, createElement: (t) => new N(t), createTextNode: (t) => Object.assign(new N("#text"), { _t: t }) };
const localStorage = { getItem: () => null, setItem() {} }, handed = [];
const window = { onLedgers: (view, error) => handed.push([!!view, error]) };
let now = 0, reply = null, tick = null;
Date.now = () => now;
const setTimeout = (f) => f(), setInterval = (f) => { tick = f; };
function XMLHttpRequest() { this.open = () => {}; this.send = () => { if (reply == null) return this.onerror(); this.status = reply[0]; this.responseText = reply[1]; this.onload(); }; }
const at = (minutes, answer) => { now = minutes * 60000; reply = answer; tick ? tick() : null; return {
  sum: $("il-sum").textContent, count: $("n-il").textContent, check: $("il-check").textContent, checkBad: /bad/.test($("il-check").className),
  goalsCheck: $("goals-check").hidden, rows: $("il-rows").textContent, old: /il-old/.test($("il-rows").className), handed: handed[handed.length - 1] }; };
"""
BODY = {"totals": {"sessions": 1, "errors": 0, "items_open": 0, "items_answered": 0, "tasks_open": 1, "tasks_running": 0},
        "sessions": [{"session": "tm-architect", "architect": True, "project": "/work/il", "error": None, "goals": [], "items": [], "tasks": [],
                      "counts": {"tasks_open": 1, "tasks_running": 0, "items_open": 0, "items_answered": 0}, "age_s": 5}],
        "daily_check": {"status": "ok", "result": "ok", "age_s": 60, "sessions": 1}}


def run(*steps, first=True):
    block = SRC[SRC.index("/* BEGIN ilLedgers"):SRC.index("/* END ilLedgers */")]
    block = block[block.index("(function () {"):]
    js = "[%s]" % ", ".join("at(%d, %s)" % (m, json.dumps(a)) for m, a in steps)
    start = json.dumps([200, json.dumps(BODY)]) if first else "null"
    return node(FAKE + HARNESS + "reply = %s;\n" % start + region("dailyCheck") + block + "console.log(JSON.stringify(%s));" % js)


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
