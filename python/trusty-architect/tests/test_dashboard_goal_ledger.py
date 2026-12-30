"""#14005: the Goals section shows the Architect's Intent Ledger; the dashboard's own records only add sessions, brief and kind.

goalView() (the page, run under node) and il_check.shown_goals() (the daily check) are one rule in two languages. Both run every case of
fixtures/dashboard/goal_ledger_cases.json; the case names start with the letter of the rule they prove. The page tests take the
functions out of the shipped index.html and skip without node.
"""
import json
import os
import re
import shutil
import subprocess

import pytest

import il_check
from test_dashboard_live_progress import fn_src
from test_dashboard_progress import FAKE, PAGES

HERE = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(HERE, "fixtures", "dashboard", "goal_ledger_cases.json"), encoding="utf-8") as _f:
    CASES = json.load(_f)
with open(PAGES[0], encoding="utf-8") as _f:
    SRC = _f.read()
needs_node = pytest.mark.skipif(not shutil.which("node"), reason="node not installed")
each_case = pytest.mark.parametrize("case", CASES, ids=[c["name"] for c in CASES])


def region(name):
    return re.search(r"/\* BEGIN %s \*/(.*?)/\* END %s \*/" % (name, name), SRC, re.S).group(1)


def const(name):
    """A one-line `const name = …;` of the page."""
    return re.search(r"^  const %s = .*$" % name, SRC, re.M).group(0)


def node(js):
    r = subprocess.run(["node", "-e", js], capture_output=True, text=True, timeout=30)
    assert r.returncode == 0, r.stderr
    return json.loads(r.stdout)


def page(body, view=None, records=()):
    """`body` after the page's own goal functions, with `goals` the store's docs and `ledger` the last GET /api/il answer."""
    names = ("allGoalsEff", "goalsNow", "kindOf", "goalsOf", "parkedGoals", "byRank", "paintLedgerLine", "renderBareGoal", "goalRows")
    return node("\n".join([
        FAKE, "N.prototype.replaceChildren = function (...cs) { this.children = cs; this._t = ''; };",
        "const SESSION = false; let ledgerSeen = null; const refRows = new Map();",
        "let goals = %s, ledger = { state: 'ok', view: %s, error: '' };" % (json.dumps(list(records)), json.dumps(view)),
        *[region(n) for n in ("park", "goalPark", "goalDone", "goalLedger", "factory")], *[fn_src(SRC, n) for n in names],
        *[const(n) for n in ("ledgerGoals", "ledgerKey", "setAside", "goalJumpText", "sessionGoals")], body]))


def test_every_rule_has_a_case():
    assert {c["name"][0] for c in CASES if c["name"][1] == "_"} == set("abcdefgijklm")   # h is a change over time: its own test


@each_case
def test_the_daily_check_reads_the_ledger_by_the_rules(case):
    got = il_check.shown_goals(case["view"])
    assert (got["state"], [[g[k] for k in il_check.SHOWN] for g in got["goals"]]) == (case["want"]["state"], case["want"]["shown"])


@needs_node
@each_case
def test_the_page_maps_the_goals_by_the_rules(case):
    got = node(region("goalLedger") + "console.log(JSON.stringify(goalView(%s, %s)));" % (json.dumps(case["view"]), json.dumps(case["records"])))
    want = case["want"]
    assert (got["state"], [[g[k] for k in il_check.SHOWN] for g in got["goals"]]) == (want["state"], want["shown"])
    assert {g["id"]: g["record"] for g in got["goals"] if g["record"]} == want["record"]
    assert {g["id"]: g.get("part") for g in got["goals"] if g.get("part")} == want["part"]
    assert {a["id"]: a["by"] for a in got["apart"]} == want["apart"]
    assert [a["id"] for a in got["apart"] if a.get("parked")] == want["parked"]


def case(name):
    c = next(c for c in CASES if c["name"].startswith(name))
    return c["view"], c["records"]


@needs_node
def test_a_shown_goal_has_the_ledger_s_values_and_the_record_s_sessions_brief_and_kind():
    got = page("console.log(JSON.stringify(allGoalsEff()));", *case("a_"))
    assert len(got) == 1
    assert {k: got[0][k] for k in ("id", "ledger", "rank", "title", "finish_line", "status", "sessions", "brief", "kind")} == {
        "id": "G05", "ledger": "ab-G05", "rank": 2, "title": "ledger ab-G05", "finish_line": "done when shipped", "status": "active",
        "sessions": ["tm-one"], "brief": "alpha/docs/notes/x.md", "kind": "standing"}


@needs_node
def test_the_other_goals_on_a_record_link_to_the_main_goal_and_have_no_controls():
    got = page(ROW + fn_src(SRC, "renderGoal") + """
        const went = [], gotoRef = (id) => went.push(id);
        const rows = goalRows(allGoalsEff(), "standing"), link = rows[1].find((n) => n.tagName === "button");
        link.forEach((b) => b.listeners.click({ preventDefault() {} }));
        console.log(JSON.stringify([allGoalsEff().map((g) => [g.id, g.part, g.sessions || null, g.brief || null, g.kind || null]),
          link.map((b) => b.textContent), went, rows.map((r) => r.textContent.includes("clash")), rows.map((r) => r.find((n) => n.tagName === "b").length)]));""", *case("d_of"))
    assert got[0] == [["G05", None, ["tm-one"], "alpha/docs/notes/x.md", "standing"], ["ab-G06", "G05", None, None, None]]
    assert got[1:4] == [["part of G05"], ["G05"], [False, False]]
    assert got[4][0] > 0 and got[4][1] == 0   # the main goal keeps its controls


@needs_node
def test_done_and_active_are_the_ledger_s_in_the_list_and_at_the_session():
    body = """const ids = (l) => l.map((g) => g.id), s = { id: "S01", name: "tm-one" };
        console.log(JSON.stringify([ids(goalsOf("standing")), ids(allGoalsEff().filter(goalIsDone)), sessionGoals(s).map(goalJumpText), ids(goalsServing(s, allGoalsEff()))]));"""
    assert page(body, *case("g_done")) == [[], ["G05"], ["G05 · ledger ab-G05 (complete)"], []]
    assert page(body, *case("g_active")) == [["G05"], [], ["G05 · ledger ab-G05"], ["G05"]]   # G06's record is removed: not paired


@needs_node
def test_h_a_rank_the_ledger_gets_later_is_shown_without_a_reload():
    view, records = case("a_")
    later = json.loads(json.dumps(view))
    later["sessions"][0]["goals"][0]["rank"] = 4
    body = """const rank = () => goalsOf("standing").map((g) => g.rank), out = [rank()];
        ledger = { state: "ok", view: %s, error: "" }; out.push(rank());     // what window.onLedgers does with the next answer
        console.log(JSON.stringify(out));""" % json.dumps(later)
    assert page(body, view, records) == [[2], [4]]


def test_h_the_page_hands_every_ledger_answer_to_the_goals_section():
    block = SRC[SRC.index("BEGIN ilLedgers"):SRC.index("END ilLedgers")]
    assert 'hand(data, "")' in block and "setInterval(poll, 30000)" in block
    assert "window.onLedgers = (view, error) => { ledger = {" in SRC


@needs_node
def test_a_park_only_the_record_has_moves_no_goal_until_the_ledger_has_it():
    view, records = case("a_")
    records = [dict(records[0], parked={"until": None, "at": "2026-01-01T00:00:00Z", "by": "x", "choice": "owner"})]
    body = "console.log(JSON.stringify([goalsOf('standing').length, parkedGoals().length]));"
    assert page(body, view, records) == [1, 0]
    view = json.loads(json.dumps(view))
    view["sessions"][0]["goals"][0]["status"] = "parked"
    assert page(body, view, [dict(records[0], parked=None)]) == [0, 1]


@needs_node
def test_a_goal_without_a_record_gets_no_controls_and_is_not_offered_to_them():
    got = page("console.log(JSON.stringify([allGoalsEff().map((g) => [g.id, g.bare]), goalsOf('standing').concat(goalsOf('directed')).map((g) => g.id)]));", *case("i_a_goal"))
    assert got == [[["G05", False], ["ab-G07", True]], ["G05"]]
    assert fn_src(SRC, "renderBareGoal").count('el("button"') == 1   # the "part of" link, and no control


@needs_node
@pytest.mark.parametrize("name, has, bad", [
    ("f_a_missing", "not readable (state.json missing)", True), ("f_no_answer", "not readable", True),
    ("j_", "No Architect ledger here. The goals of each session are in the ledger section.", False),
    ("k_", "No Architect ledger here. The goals of each session are in the ledger section.", False)])
def test_without_a_ledger_one_line_says_so_and_no_old_goal_is_shown(name, has, bad):
    got = page("""const p = new N("p"); p.classList = { toggle(c, on) { p.mark = on; } };
        const $ = () => p;
        paintLedgerLine(goalsNow());
        console.log(JSON.stringify([p.hidden, p.mark, p.textContent, p.find((n) => n.tagName === "a").map((a) => a.href), allGoalsEff(), goalsNow().apart]));""", *case(name))
    assert has in got[2]
    assert (got[0], got[1], got[3], got[4], got[5]) == (False, bad, [] if bad else ["#view/sessions/ledgers"], [], [])


def test_the_page_never_falls_back_to_its_own_goal_records():
    body = fn_src(SRC, "renderGoals")
    assert 'off = !!lg && lg.state !== "ok"' in body and "paintLedgerLine(lg)" in body
    for i in ("goals-ledger", "goals-check", "list-gn", "n-gn", "sub-gn", "il-check"):
        assert SRC.count('id="%s"' % i) == 1, i


@needs_node
@pytest.mark.parametrize("check, bad, has", [
    ({"status": "ok", "result": "ok", "age_s": 7200, "sessions": 5}, False, ["ok, 2 h ago, 5 live sessions"]),
    ({"status": "ok", "result": "ok", "age_s": 60, "sessions": 1, "pending": ["tm-new"]}, False, ["1 live session.", "New, not judged yet: tm-new."]),
    ({"status": "failed", "result": "failed", "age_s": 60, "sessions": 2, "findings": [{"session": "tm-a", "problem": "no ledger"}], "findings_total": 3}, True,
     ["failed, 1 min ago", "3 findings.", "tm-a: no ledger", "and 2 more"]),
    ({"status": "failed", "age_s": None, "error": "il-check.json is unusable: ValueError"}, True, ["failed", "unusable"]),
    ({"status": "unknown", "result": "unknown", "age_s": 60, "error": "a tmux server could not be read"}, True, ["unknown", "a tmux server could not be read."]),
    ({"status": "missed", "result": "ok", "age_s": 30 * 3600}, True, ["missed. The last run was 30 h ago (ok)."]),
    ({"status": "never", "age_s": None}, True, ["never run."]),
    (None, True, ["does not report it"])])
def test_the_page_shows_the_daily_check_with_age_and_findings(check, bad, has):
    got = node(region("dailyCheck") + "console.log(JSON.stringify(dailyCheckView(%s)));" % json.dumps(check))
    text = "\n".join([got["line"], *got["items"]])
    assert got["bad"] is bad
    assert not [h for h in has if h not in text], text


def test_the_daily_check_is_painted_from_the_answer_and_an_answer_that_fails_is_not_ok():
    block = SRC[SRC.index("BEGIN ilLedgers"):SRC.index("END ilLedgers")]
    assert "check(dailyCheckView(data.daily_check))" in block
    assert "x.onerror = x.ontimeout = function () { fail(" in block and "else fail(x.status)" in block
    assert re.search(r"check\(\{ bad: true, line: \"Daily ledger check: not known", block)


@needs_node
def test_one_session_name_in_two_projects_is_two_ledger_rows():
    block = SRC[SRC.index("BEGIN ilLedgers"):SRC.index("END ilLedgers")]
    fns = block[block.index("  function el("):block.index("  function paint(force)")]
    counts = {k: 0 for k in ("goals", "items_open", "items_answered", "tasks_open", "tasks_running")}
    rows = [{"session": "tm-x", "project": p, "state_path": p, "error": None, "goals": [], "items": [], "tasks": [], "counts": counts, "age_s": 5}
            for p in ("/work/alpha", "/work/beta")]
    got = node(FAKE.replace("function el(", "function fakeEl(") + "const document = { createElement: (t) => new N(t), createTextNode: (t) => Object.assign(new N('#text'), { _t: t }) };"
               "const open = { 's:/work/alpha:tm-x': true };" + fns +
               "console.log(JSON.stringify(%s.map((s) => { const d = build(s, true); return [d.open, d.children[0].textContent]; })));" % json.dumps(rows))
    assert [(o, "alpha" in t, "beta" in t) for o, t in got] == [(True, True, False), (False, False, True)]


# What renderGoal() calls beside the functions under test: no store, no controls.
ROW = """Object.defineProperty(N.prototype, "childNodes", { get() { return this.children; } });
    N.prototype.classList = { add() {} };
    const effort = null, tunes = [], priorities = [], sessionRows = new Map(), optimisticTune = new Set();
    function pendingRemoval() { return null; } function bindOpen() {} function idTitle(id, t) { return el("span", "", id + " " + t); }
    function clampBias() { return 0; } function effortSummary() { return el("i"); } function tunePending() { return false; } function briefDoc() { return false; }
    function goalStatusLine() { return ""; } function effortDetailRows() { return []; } function utc(v) { return txt(v); }
    function addKV(kv, k, v) { const d = new N("dd"); kv.append(d); return d; }
    function tuneControl() { return el("b"); } function briefControl() {} function overflowControl() { return el("b"); }
"""


@needs_node
@pytest.mark.parametrize("status, parked, chips, aside", [
    ("active", {"until": None}, [], False),                                  # parked only in the dashboard's record
    ("parked", None, ["parked"], True),                                      # parked only in the ledger
    ("parked", {"until": None}, ["parked until unparked"], True),
    ("parked", "no record", ["parked"], True), ("active", "no record", [], False)])
def test_the_parked_chip_and_style_follow_the_ledger(status, parked, chips, aside):
    view, records = case("a_")
    view = json.loads(json.dumps(view))
    view["sessions"][0]["goals"][0]["status"] = status
    records = [] if parked == "no record" else [dict(records[0], parked=parked)]
    got = page(ROW + fn_src(SRC, "renderGoal") + """
        const row = goalRows(allGoalsEff(), "standing")[0];
        console.log(JSON.stringify([row.find((n) => /park-chip/.test(n.className)).map((n) => n.textContent), / gparked/.test(row.className)]));""", view, records)
    assert got == [chips, aside]


VIZ_GOAL = {"id": "G05", "rank": 7, "title": "old title", "lifecycle": "done", "sessions": ["tm-one"]}


def treemap(body, view, records):
    """`body` after the Treemap's own model functions; `boxes()` are its goal boxes as [label, sub, opens something]."""
    viz = region("viz")
    consts = [re.search(r"^    const %s = .*$" % n, viz, re.M).group(0) for n in ("goalKey", "goalDoc", "goalName", "DONE", "kindOf", "plural", "KIND_NAME")]
    return page("\n".join([
        "const HOUR = 3600e3, st = { range: '24h', hidden: new Set(), data: null, il: null, err: '', showDone: false }, items = [], gotoRef = () => {};",
        "const sessions = [{ id: 'S01', name: 'tm-one', goal: 'G05' }], tm = { dim: 'goal', sel: '' }, P = { clientWidth: 900 }; Date.now = () => 0;",
        "(() => {", *consts, *[fn_src(viz, n) for n in ("winOf", "tokensInWindow", "buildTm")],
        "const boxes = () => buildTm('goal').kids.map((k) => [k.label, k.sub, !!k.go]);", body, "})();"]), view, records)


@needs_node
def test_the_treemap_s_goal_boxes_have_the_ledger_s_title_and_status():
    body = "console.log(JSON.stringify(boxes()));"
    view, _ = case("a_")
    assert treemap(body, view, [VIZ_GOAL]) == [["G05 · ledger ab-G05", "", True]]              # done in the record, active in the ledger
    view = json.loads(json.dumps(view))
    view["sessions"][0]["goals"][0]["status"] = "done"
    assert treemap(body, view, [dict(VIZ_GOAL, lifecycle="active")]) == [["G05 · ledger ab-G05", "done", True]]


@needs_node
@pytest.mark.parametrize("name", ["f_a_missing", "f_no_answer", "j_", "e_"])
def test_the_treemap_shows_no_value_of_a_goal_record_the_ledger_does_not_have(name):
    records = [dict(VIZ_GOAL, id="G09")] if name == "e_" else [VIZ_GOAL]
    got = treemap("console.log(JSON.stringify(boxes()));", case(name)[0], records)
    assert [records[0]["id"], "", True] in got
    assert "old title" not in json.dumps(got) and "done" not in json.dumps(got)


@needs_node
@pytest.mark.parametrize("name", ["drawGraph", "drawTreemap"])
def test_a_ledger_change_redraws_the_graph_and_the_treemap(name):
    sig = re.search(r"const sig = (JSON\.stringify\(.*\));", fn_src(region("viz"), name)).group(1)
    view, _ = case("a_")
    later = json.loads(json.dumps(view))
    later["sessions"][0]["goals"][0]["title"] = "new title"
    got = treemap("""const sig = () => %s, out = [sig(), sig()];
        ledger = { state: "ok", view: %s, error: "" }; out.push(sig());
        ledger = { state: "failed", view: null, error: "no answer" }; out.push(sig());
        console.log(JSON.stringify([out[0] === out[1], new Set(out).size]));""" % (sig, json.dumps(later)), view, [VIZ_GOAL])
    assert got == [True, 3]


def test_the_projects_view_says_when_a_tmux_server_could_not_be_read():
    assert 'data.sources.fleet === "missing"' in SRC
    assert '(unread ? "A tmux server could not be read, so a live session may be missing here. " : "")' in SRC


@needs_node
def test_a_parked_record_without_a_ledger_goal_is_on_the_parked_tab_and_says_so():
    view, records = case("m_")
    got = page(ROW + fn_src(SRC, "renderGoal") + const("apartRest") + """
        const rows = goalRows(parkedGoals(), "standing");
        console.log(JSON.stringify([parkedGoals().map((g) => g.id), apartRest().map((g) => g.id),
          rows.map((r) => r.find((n) => n.tagName === "span" && /chip/.test(n.className)).map((n) => n.textContent)),
          rows.map((r) => [/ gparked/.test(r.className), r.find((n) => n.tagName === "b").length])]));""", view, records)
    assert got[0] == ["G08", "G0c", "G0d"] and got[1] == ["G09", "G0e"]
    assert [[c for c in chips if "parked" in c or c == "not in the ledger"] for chips in got[2]] == [
        ["not in the ledger", "parked"], ["not in the ledger", "parked until unparked"], ["not in the ledger", "parked"]]
    assert got[3] == [[True, 1]] * 3   # dimmed; the only control left is the menu, no effort buttons
    assert "const apartL = lg ? apartRest() : [];" in fn_src(SRC, "renderGoals")
