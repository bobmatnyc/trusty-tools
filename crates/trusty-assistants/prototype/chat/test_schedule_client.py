"""The page's schedule confirm card (#13112 slice 4).

Why: an owner turn whose answer carries one ```schedule block shows a card,
and the plan is made only on Create, with the zone shown, through
``POST <prefix>/plans``. A thread the owner did not start (origin ``task``)
never gets a card, so a scheduled run cannot propose another.
What: runs the page's own script under Node against a stand-in DOM (the
``test_pending_action_client.py`` approach). Saved turns in an ``owner`` and in
a ``task`` thread, and one live streamed turn, carry the same block; the test
reads each reply's card or note, clicks Create once and reads the body the
page posted. Fixtures are synthetic.
Limits: the stand-in DOM does no layout; phone and desktop widths need a browser.
Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_schedule_client`` from this directory.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_stream_reader import STREAM_STUB

PAGE = Path(__file__).resolve().parent / "static" / "index.html"

BLOCK = {"instruction": "Summarize my unread email", "rule": {"kind": "daily", "at": "08:00"}, "title": "Morning mail"}
THREAD = "thr_" + "1" * 16  # the harness's saved thread


def answer(block: object) -> str:
    body = block if isinstance(block, str) else json.dumps(block)
    return f"I can set that up.\n\n```schedule\n{body}\n```"


HARNESS = r"""
const fs = require("fs");
const html = fs.readFileSync(process.argv[2], "utf8");
const CASES = JSON.parse(process.argv[3]);
const ORIGIN = process.argv[4];
const LIVE = process.argv[5];
const STORE = JSON.parse(process.argv[6]); // the console's plan list; a POST adds to it
const PLANS_DOWN = process.argv[7] === "down";
const code = html.slice(html.lastIndexOf("<script>") + 8, html.lastIndexOf("</script>"));
function node(tag) {
  const t = { tagName: String(tag).toLowerCase(), children: [], attrs: {}, dataset: {}, style: {},
    hidden: false, value: "", disabled: false, className: "", _text: "" };
  const p = new Proxy(t, {
    get(o, k) { if (k in o) return o[k]; if (typeof k === "symbol") return undefined; return () => node("x"); },
    set(o, k, v) { o[k] = v; return true; },
  });
  t.append = (...xs) => xs.forEach((x) => { if (typeof x !== "string") x.parent = p; t.children.push(typeof x === "string" ? text(x) : x); });
  t.replaceChildren = (...xs) => { t.children = []; t.append(...xs); };
  t.remove = () => { if (t.parent) t.parent.children = t.parent.children.filter((c) => c !== p); };
  t.setAttribute = (k, v) => { t.attrs[k] = String(v); };
  t.getAttribute = (k) => t.attrs[k];
  t.classList = { add(c) { t.className += " " + c; }, remove(c) { t.className = t.className.split(" ").filter((x) => x !== c).join(" "); } };
  Object.defineProperty(t, "textContent", {
    get() { return t._text + t.children.map((c) => c.textContent).join(""); },
    set(v) { t.children = []; t._text = String(v); } });
  return p;
}
const text = (s) => ({ tagName: "#text", children: [], textContent: String(s) });
const byId = {};
global.document = { getElementById: (id) => (byId[id] = byId[id] || node("div")),
  createElement: (tag) => node(tag), createElementNS: (ns, tag) => node(tag), createTextNode: text };
global.window = global;
document.body = node("body");
global.isSecureContext = true;
""" + STREAM_STUB + r"""const SAVED = { id: "thr_" + "1".repeat(16), assistant: "uat", name: "Saved", name_source: "model", project: "p", updated: 1,
  origin: ORIGIN, turns: CASES.map((c, i) => Object.assign({ turn_id: "h" + i, at: "09:00", text: "q", attachments: [], reply: c.reply, state: "done" }, c.extra || {})),
  scheduled: JSON.parse(process.argv[9] || "[]") };
const posts = [];
global.fetch = async (url, opts) => {
  let body = { mode: "console", backend: "console", default: "uat", assistants: [{ id: "uat", name: "Uat", instructions: "", answering: 0 }] };
  let status = 200;
  if (/\/api\/threads/.test(url)) body = { threads: [SAVED] };
  if (url === "/api/assistants/uat/threads/" + SAVED.id) body = SAVED;
  if (/chat\/turn$/.test(url)) body = { turn_id: "T1", attachments: [], thread: Object.assign({}, SAVED, { turns: undefined }) };
  if (/\/plans$/.test(url) && opts && opts.method === "POST") {
    const b = JSON.parse(opts.body), id = "p" + (STORE.length + 1);
    posts.push({ url, body: b }); STORE.push({ id, state: "active", instruction: b.instruction, rule: b.rule, tz: b.tz });
    body = { plan: { id } }; status = 201;
  } else if (/\/plans$/.test(url)) {
    body = PLANS_DOWN ? { state: "unavailable", reason: "console plans: HTTP 503" } : { state: "ok", source: "console", plans: STORE };
  }
  return { ok: status < 300, status, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 20));
const walk = (n, f) => { f(n); (n.children || []).forEach((c) => walk(c, f)); };
const replies = () => { const out = []; walk(byId.events, (n) => { if (/\bassistant\b/.test(n.className)) out.push(n); }); return out; };
const find = (n, cls) => { let hit = null; walk(n, (c) => { if (!hit && c.className === cls) hit = c; }); return hit; };
const card = (ev) => {
  const box = find(ev, "sched"), note = find(ev, "sched-note");
  if (!box) return { card: false, note: note ? note.textContent : null };
  const t = (cls) => { const n = find(box, cls); return n ? n.textContent : null; };
  const b = find(box, "sched-create");
  const other = find(box, "sched-elsewhere"); // #14325: only when shown
  return { ...(other && !other.hidden ? { elsewhere: other.textContent } : {}), card: true, instruction: t("sched-instruction"), when: t("sched-when"), zone: t("sched-zone"), drafts: t("sched-drafts"),
    done: t("sched-done"), create: b ? (b.disabled ? "disabled" : "enabled") : null, error: find(box, "sched-error") && !find(box, "sched-error").hidden ? t("sched-error") : null };
};
const out = { history: [], posts };
(async () => {
  new Function(code)();
  await tick();
  replies().forEach((r) => out.history.push(card(r)));
  // #13112: each reply in order: the scheduled label, or null for an ordinary reply; and the reply text.
  out.order = replies().map((r) => { const s = find(r, "sched-sent"), b = find(r, "bubble"); return [s ? s.textContent : null, b ? b.textContent : ""]; });
  const EVENTS = JSON.parse(process.argv[10] || "[]"); // [[event, data], ...] played in place of the one chunk
  if (LIVE || EVENTS.length) {
    const n0 = replies().length;
    byId.text.value = "go"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
    const es = sources[sources.length - 1];
    if (EVENTS.length) {
      for (const [k, d] of EVENTS) await fire(es, k, d);
      await tick(); await tick();
    } else if (process.argv[8] === "lost") {
      // See #13125: the stream ends without its reply; follow() re-reads the thread, which saved it.
      SAVED.turns.push({ turn_id: "T1", at: "09:01", text: "go", attachments: [], reply: LIVE, state: "done" });
      await es.drop(); await tick(); await tick(); await tick();
    } else {
      await fire(es, "chunk", { text: LIVE });
      await fire(es, "done", {}); await tick(); await tick();
    }
    out.live = card(replies()[n0]);
    out.liveText = find(replies()[n0], "bubble").textContent; // #13175: the reply text as drawn
  }
  let clicked = false;
  for (const r of replies()) {
    const b = find(r, "sched-create");
    if (b) {
      const first = b.onclick(); b.onclick(); // a second click while the POST runs makes no second POST
      await first; clicked = true; await tick(); out.after = find(r, "sched-done") && find(r, "sched-done").textContent; break;
    }
  }
  out.store = STORE;
  out.clicked = clicked;
  out.zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  console.log(JSON.stringify(out));
})();
"""


def run(cases: list[dict], origin: str = "owner", live: str = "", plans: list | None = None, down: bool = False,
        lost: bool = False, scheduled: list | None = None, events: list | None = None, zone: str = "") -> dict:
    """One page load, in the browser zone ``zone`` (else this machine's): ``cases`` as saved turns, ``plans`` as the console's list (a POST adds to it),
    ``scheduled`` as the thread read's scheduled runs (#13112), ``events`` as one live turn's stream."""
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(HARNESS, encoding="utf-8")
        argv = ["node", str(script), str(PAGE), json.dumps(cases), origin, live, json.dumps(plans or []),
                "down" if down else "up", "lost" if lost else "streamed", json.dumps(scheduled or []),
                json.dumps(events or [])]
        env = {**os.environ, "TZ": zone} if zone else None
        done = subprocess.run(argv, capture_output=True, text=True, timeout=30, check=False, env=env)
    assert done.returncode == 0, done.stderr
    return json.loads(done.stdout.strip().splitlines()[-1])


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ScheduleCardPageTests(unittest.TestCase):
    def test_an_owner_turn_shows_the_card_and_create_posts_the_browser_zone(self) -> None:
        got = run([{"reply": answer(BLOCK)}])
        self.assertEqual(got["history"], [{"card": True, "instruction": "Summarize my unread email",
                                           "when": "Every day at 08:00", "zone": f"Times are in {got['zone']}",
                                           "drafts": "Drafts only, never sends", "done": None, "create": "enabled",
                                           "error": None}])
        self.assertTrue(got["clicked"])
        # See #13112: the card names its thread, so the plan's results show there.
        self.assertEqual(got["posts"], [{"url": "/api/assistants/uat/plans",
                                         "body": {**BLOCK, "tz": got["zone"], "origin_thread": THREAD}}])
        self.assertEqual(got["after"], "Scheduled task created: p1")

    # See #12800: a routine check posts its check; a thread that is no owner's shows no card for one.
    def test_a_check_block_posts_its_check_and_only_after_the_click(self) -> None:
        check = {"source": "email", "account": "work", "selection": ["INBOX"]}
        block = {"instruction": "Tell me what needs me", "rule": {"kind": "every", "secs": 900}, "tz": "UTC", "check": check}
        got = run([{"reply": answer(block)}])
        self.assertEqual([p["body"] for p in got["posts"]], [{**block, "origin_thread": THREAD}])
        self.assertIn("It has no tools", got["history"][0]["drafts"])
        self.assertEqual(run([{"reply": answer(block)}], down=True)["posts"], [])
        self.assertEqual(run([{"reply": answer(block)}], origin="event")["posts"], [])

    # See #14325: a zone the block names is the zone shown and posted; London's clocks change on 2027-03-28.
    def test_a_named_zone_is_shown_and_posted(self) -> None:
        for tz, rule in (("UTC", {"kind": "weekly", "weekday": "fri", "at": "16:00"}),
                         ("Europe/London", {"kind": "once", "at": "2027-03-27T16:00"}),
                         ("Europe/London", {"kind": "once", "at": "2027-03-29T16:00"})):
            block = {"instruction": "Check the build", "rule": rule, "tz": tz}
            got = run([{"reply": answer(block)}])
            self.assertEqual((got["history"][0]["card"], got["history"][0].get("zone")), (True, f"Times are in {tz}"))
            self.assertEqual([p["body"] for p in got["posts"]], [{**block, "origin_thread": THREAD}])
            again = run([{"reply": answer(block)}], plans=got["store"])
            self.assertEqual((again["history"][0]["done"], again["posts"]), ("Already scheduled (plan p1)", []))

    # See #14325: a 16:00 UTC plan exists and the owner says "make that 16:00 my time".
    def test_a_plan_in_another_zone_is_named_beside_create(self) -> None:
        block = {"instruction": "Check the build", "rule": {"kind": "weekly", "weekday": "fri", "at": "16:00"}}
        held = {"id": "p1", "state": "active", **block, "tz": "UTC"}
        home = "America/New_York"
        got = run([{"reply": answer(block)}], plans=[held], zone=home)
        card = got["history"][0]
        self.assertEqual((card["zone"], card["done"], card.get("elsewhere"), card["create"]),
                         (f"Times are in {home}", None, "Already scheduled in UTC (plan p1)", "enabled"))
        self.assertEqual([p["body"]["tz"] for p in got["posts"]], [home])
        again = run([{"reply": answer(block)}], plans=got["store"], zone=home)["history"][0]
        self.assertEqual((again["done"], again.get("elsewhere"), again["create"]), ("Already scheduled (plan p2)", None, None))
        # Another name of the zone shown is that zone; a block that names its zone gets no such line.
        alias = run([{"reply": answer(block)}], plans=[{**held, "tz": "US/Eastern"}], zone=home)["history"][0]
        self.assertEqual((alias["done"], alias["create"]), ("Already scheduled (plan p1)", None))
        named = run([{"reply": answer({**block, "tz": home})}], plans=[held], zone=home)["history"][0]
        self.assertEqual((named["done"], named.get("elsewhere"), named["create"]), (None, None, "enabled"))
        # The zone is drawn as text: the one line holds it verbatim.
        markup = run([{"reply": answer(block)}], plans=[{**held, "tz": "<img src=x>"}], zone=home)["history"][0]
        self.assertEqual(markup.get("elsewhere"), "Already scheduled in <img src=x> (plan p1)")

    def test_an_unknown_zone_is_refused_and_never_replaced(self) -> None:
        for tz in ("Mars/Base", "UTC+5"):
            got = run([{"reply": answer({**BLOCK, "tz": tz})}])
            self.assertEqual(got["history"][0]["card"], False)
            self.assertIn(f'"{tz}" cannot be used, so no task was proposed', got["history"][0]["note"])
            self.assertEqual((got["clicked"], got["posts"]), (False, []))

    # See #13112 fix round: a reload shows the same card again; the plan list stops a second POST.
    def test_after_a_reload_the_same_block_shows_already_scheduled_and_posts_nothing(self) -> None:
        first = run([{"reply": answer(BLOCK)}])
        self.assertEqual(len(first["posts"]), 1)
        again = run([{"reply": answer(BLOCK)}], plans=first["store"])
        self.assertEqual(again["history"][0]["done"], "Already scheduled (plan p1)")
        self.assertIsNone(again["history"][0]["create"])
        self.assertEqual((again["clicked"], again["posts"]), (False, []))
        # See #13112: a paused, complete or missed plan still holds the block; the card says which.
        held = first["store"][0]
        for plan, want in (({**held, "state": "paused"}, "Already scheduled, paused (plan p1)"),
                           ({**held, "state": "complete", "tz": "UTC", "last_slot": "2027-01-05T08:00:00Z"},
                            "Ran on 2027-01-05 08:00 (plan p1)"),
                           ({**held, "state": "missed"}, "Missed its run time (plan p1)")):
            got = run([{"reply": answer(BLOCK)}], plans=[plan], zone=plan["tz"])
            self.assertEqual((got["history"][0]["done"], got["history"][0]["create"]), (want, None), plan["state"])
            self.assertEqual((got["clicked"], got["posts"]), (False, []), plan["state"])
        deleted = run([{"reply": answer(BLOCK)}], plans=[{**held, "state": "deleted"}])
        self.assertEqual(len(deleted["posts"]), 1, "a deleted plan is not a duplicate")

    def test_a_plan_list_that_cannot_be_read_keeps_create_off(self) -> None:
        got = run([{"reply": answer(BLOCK)}], down=True)
        self.assertEqual(got["history"][0]["create"], "disabled")
        self.assertIn("Could not check the existing scheduled tasks", got["history"][0]["error"])
        self.assertEqual(got["posts"], [])

    def test_a_task_thread_or_a_turn_naming_another_origin_gets_no_card_and_no_post(self) -> None:
        got = run([{"reply": answer(BLOCK)}], origin="task")
        self.assertEqual((got["history"], got["clicked"], got["posts"]), ([{"card": False, "note": None}], False, []))
        got = run([{"reply": answer(BLOCK), "extra": {"origin": "scheduled"}}])
        self.assertEqual((got["history"], got["posts"]), ([{"card": False, "note": None}], []))

    # See #13112 crit 4: tool output never creates a task. The page never receives a tool's output: the server
    # sends it to the ledger only and streams a bare ``tool`` state event (turn_stream.py ``emit_script``), and a
    # saved turn keeps ``work`` steps (narration text, tool ms) and ``result``, the text after the last tool step
    # (``Work.record``). A valid block in the text around a tool call, absent from the final answer, gives no card.
    def test_a_block_in_a_turns_tool_step_work_but_not_its_final_answer_gets_no_card_and_no_post(self) -> None:
        said = answer(BLOCK) + "\n"  # narration before the tool step
        saved = {"reply": said + "Done.", "extra": {"work": [{"kind": "text", "text": said}, {"kind": "tool", "ms": 5}],
                                                     "result": "Done."}}
        events = [["chunk", {"text": said}], ["tool", {"state": "running"}], ["tool", {"state": "done"}],
                  ["chunk", {"text": "Done."}], ["done", {}]]
        got = run([saved], events=events)
        self.assertEqual((got["history"], got["live"]), ([{"card": False, "note": None}], {"card": False, "note": None}))
        self.assertEqual((got["clicked"], got["posts"]), (False, []))

    def test_a_live_answer_shows_the_card(self) -> None:
        got = run([], live=answer({"instruction": "Check the build", "rule": {"kind": "hourly"}}))
        self.assertEqual(got["live"]["card"], True)
        self.assertEqual((got["live"]["when"], got["live"]["drafts"]), ("Every hour, on the hour", None))

    # See #13125: a reply recovered by the re-read after a lost stream gets the same card and exclusions.
    def test_a_reply_recovered_by_the_reread_shows_the_card_and_a_task_thread_does_not(self) -> None:
        got = run([], live=answer(BLOCK), lost=True)
        self.assertEqual((got["live"]["card"], got["live"].get("when")), (True, "Every day at 08:00"))
        self.assertEqual(len(got["posts"]), 1)
        self.assertEqual(got["posts"][0]["body"]["origin_thread"], THREAD)  # #13112: a live turn names its thread too
        got = run([], origin="task", live=answer(BLOCK), lost=True)
        self.assertEqual((got["live"], got["posts"]), ({"card": False, "note": None}, []))

    # See #13112: the thread read's scheduled runs draw after the thread's own turns, labelled, with no card.
    def test_scheduled_runs_show_after_the_threads_turns_with_their_label(self) -> None:
        runs = [{"at": "2027-01-05T08:00:00Z", "answer": "Inbox: 3 unread", "plan": "p1"},
                {"at": "2027-01-06T08:00:00Z", "answer": answer(BLOCK), "plan": "p1"},
                {"at": 5, "answer": "malformed", "plan": "p1"}]
        got = run([{"reply": "Owner answer"}], scheduled=runs)
        labels = [label for label, _ in got["order"]]
        self.assertEqual(labels[0], None)
        self.assertEqual(len(labels), 3, got["order"])
        for label in labels[1:]:
            self.assertTrue(label.startswith("Sent by scheduled task · "), label)
        self.assertIn("Inbox: 3 unread", got["order"][1][1])
        self.assertEqual(got["history"][2], {"card": False, "note": None})  # a scheduled run never proposes a plan
        self.assertEqual(got["posts"], [])

    # See #12800: a routine check's result and failure are named as such; an ordinary run keeps its label.
    def test_a_routine_check_run_is_labelled_as_a_check(self) -> None:
        at = "2027-01-05T08:00:00Z"
        runs = [{"at": at, "answer": "2 new", "plan": "p1", "check": {"title": "New post", "failed": False}},
                {"at": at, "answer": "This check failed: x", "plan": "p1", "check": {"title": "New post", "failed": True}},
                {"at": at, "answer": "report", "plan": "p2"}]
        labels = [label for label, _ in run([], scheduled=runs)["order"]]
        self.assertEqual([label.rsplit(" · ", 1)[0] for label in labels],
                         ["Routine check · New post", "Routine check failed · New post", "Sent by scheduled task"])

    def test_a_multi_day_or_broken_block_shows_a_note_and_no_card(self) -> None:
        multi = answer({"instruction": "Check mail every weekday", "rule": {"kind": "daily", "at": "08:00"}})
        got = run([{"reply": multi}, {"reply": answer('{"instruction": ')}])
        self.assertEqual([h["card"] for h in got["history"]], [False, False])
        self.assertTrue(got["history"][0]["note"].startswith("Several days a week cannot be scheduled yet"))
        self.assertEqual(got["history"][1]["note"], "Schedule not understood; no task was proposed.")
        self.assertEqual(got["posts"], [])

    # See #13175: the card stands for the block; saved, live, re-read and reloaded replies never show the fence.
    def test_the_block_is_hidden_in_saved_live_and_reloaded_replies_and_the_card_stays(self) -> None:
        lead = "I can set that up."
        saved = run([{"reply": answer(BLOCK)}])
        self.assertEqual((saved["order"][0][1], saved["history"][0]["card"]), (lead, True))
        reload = run([{"reply": answer(BLOCK)}], plans=saved["store"])
        self.assertEqual((reload["order"][0][1], reload["history"][0]["done"]), (lead, "Already scheduled (plan p1)"))
        for lost in (False, True):
            live = run([], live=answer(BLOCK), lost=lost)
            self.assertEqual((live["liveText"], live["live"]["card"]), (lead, True), "re-read" if lost else "streamed")

    def test_an_invalid_or_partial_block_shows_no_json_only_the_note(self) -> None:
        partial = "Working on it.\n\n```schedule\n" + json.dumps(BLOCK)
        cases = [{"reply": answer('{"instruction": ')}, {"reply": partial},
                 {"reply": answer(BLOCK), "extra": {"origin": "scheduled"}}]  # no card allowed: stripped all the same
        got = run(cases)
        self.assertEqual([t for _, t in got["order"]], ["I can set that up.", "Working on it.", "I can set that up."])
        not_understood = "Schedule not understood; no task was proposed."
        self.assertEqual(got["history"], [{"card": False, "note": not_understood}, {"card": False, "note": not_understood},
                                          {"card": False, "note": None}])
        live = run([], live=partial)
        self.assertEqual((live["liveText"], live["live"]), ("Working on it.", {"card": False, "note": not_understood}))
        self.assertEqual(got["posts"] + live["posts"], [])

    # See #13175: a reply that is only the block draws as an empty reply does, and the card still shows.
    def test_a_block_only_reply_draws_like_an_empty_reply_and_keeps_the_card(self) -> None:
        only = "```schedule\n" + json.dumps(BLOCK) + "\n```\n"
        got = run([{"reply": only}, {"reply": ""}])
        self.assertEqual([t for _, t in got["order"]], ["", ""])
        self.assertEqual([h["card"] for h in got["history"]], [True, False])


if __name__ == "__main__":
    unittest.main()
