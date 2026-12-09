"""The page's schedule confirm card (#13112 slice 4).

Why: an owner turn whose answer carries one ```schedule block shows a card,
and the plan is made only on Create, with the browser's zone, through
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
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

PAGE = Path(__file__).resolve().parent / "static" / "index.html"

BLOCK = {"instruction": "Summarize my unread email", "rule": {"kind": "daily", "at": "08:00"}, "title": "Morning mail"}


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
const sources = [];
global.EventSource = function (url) { this.l = {}; sources.push(this); };
EventSource.prototype.addEventListener = function (k, f) { this.l[k] = f; };
EventSource.prototype.close = function () {};
const SAVED = { id: "thr_" + "1".repeat(16), assistant: "uat", name: "Saved", name_source: "model", project: "p", updated: 1,
  origin: ORIGIN, turns: CASES.map((c, i) => Object.assign({ turn_id: "h" + i, at: "09:00", text: "q", attachments: [], reply: c.reply, state: "done" }, c.extra || {})) };
const posts = [];
global.fetch = async (url, opts) => {
  let body = { mode: "console", backend: "console", default: "uat", assistants: [{ id: "uat", name: "Uat", instructions: "", answering: 0 }] };
  let status = 200;
  if (/\/api\/threads/.test(url)) body = { threads: [SAVED] };
  if (url === "/api/assistants/uat/threads/" + SAVED.id) body = SAVED;
  if (/chat\/turn$/.test(url)) body = { turn_id: "T1", attachments: [], thread: Object.assign({}, SAVED, { turns: undefined }) };
  if (/\/plans$/.test(url) && opts && opts.method === "POST") {
    const b = JSON.parse(opts.body), id = "p" + (STORE.length + 1);
    posts.push({ url, body: b }); STORE.push({ id, state: "active", instruction: b.instruction, rule: b.rule });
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
  return { card: true, instruction: t("sched-instruction"), when: t("sched-when"), zone: t("sched-zone"), drafts: t("sched-drafts"),
    done: t("sched-done"), create: b ? (b.disabled ? "disabled" : "enabled") : null, error: find(box, "sched-error") && !find(box, "sched-error").hidden ? t("sched-error") : null };
};
const out = { history: [], posts };
(async () => {
  new Function(code)();
  await tick();
  replies().forEach((r) => out.history.push(card(r)));
  if (LIVE) {
    const n0 = replies().length;
    byId.text.value = "go"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
    const es = sources[sources.length - 1];
    if (process.argv[8] === "lost") {
      // See #13125: the stream ends without its reply; follow() re-reads the thread, which saved it.
      SAVED.turns.push({ turn_id: "T1", at: "09:01", text: "go", attachments: [], reply: LIVE, state: "done" });
      es.onerror(); await tick(); await tick(); await tick();
    } else {
      es.l.chunk({ data: JSON.stringify({ text: LIVE }) });
      es.l.done({ data: "{}" }); await tick(); await tick();
    }
    out.live = card(replies()[n0]);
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
        lost: bool = False) -> dict:
    """One page load: ``cases`` as saved turns, ``plans`` as the console's list (a POST adds to it)."""
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(HARNESS, encoding="utf-8")
        argv = ["node", str(script), str(PAGE), json.dumps(cases), origin, live, json.dumps(plans or []),
                "down" if down else "up", "lost" if lost else "streamed"]
        done = subprocess.run(argv, capture_output=True, text=True, timeout=30, check=False)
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
        self.assertEqual(got["posts"], [{"url": "/api/assistants/uat/plans",
                                         "body": {**BLOCK, "tz": got["zone"]}}])
        self.assertEqual(got["after"], "Scheduled task created: p1")

    # See #13112 fix round: a reload shows the same card again; the plan list stops a second POST.
    def test_after_a_reload_the_same_block_shows_already_scheduled_and_posts_nothing(self) -> None:
        first = run([{"reply": answer(BLOCK)}])
        self.assertEqual(len(first["posts"]), 1)
        again = run([{"reply": answer(BLOCK)}], plans=first["store"])
        self.assertEqual(again["history"][0]["done"], "Already scheduled (plan p1)")
        self.assertIsNone(again["history"][0]["create"])
        self.assertEqual((again["clicked"], again["posts"]), (False, []))
        paused = run([{"reply": answer(BLOCK)}], plans=[{**first["store"][0], "state": "paused"}])
        self.assertEqual(len(paused["posts"]), 1, "a paused plan is not a duplicate")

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

    def test_a_live_answer_shows_the_card(self) -> None:
        got = run([], live=answer({"instruction": "Check the build", "rule": {"kind": "hourly"}}))
        self.assertEqual(got["live"]["card"], True)
        self.assertEqual((got["live"]["when"], got["live"]["drafts"]), ("Every hour, on the hour", None))

    # See #13125: a reply recovered by the re-read after a lost stream gets the same card and exclusions.
    def test_a_reply_recovered_by_the_reread_shows_the_card_and_a_task_thread_does_not(self) -> None:
        got = run([], live=answer(BLOCK), lost=True)
        self.assertEqual((got["live"]["card"], got["live"].get("when")), (True, "Every day at 08:00"))
        self.assertEqual(len(got["posts"]), 1)
        got = run([], origin="task", live=answer(BLOCK), lost=True)
        self.assertEqual((got["live"], got["posts"]), ({"card": False, "note": None}, []))

    def test_a_multi_day_or_broken_block_shows_a_note_and_no_card(self) -> None:
        multi = answer({"instruction": "Check mail every weekday", "rule": {"kind": "daily", "at": "08:00"}})
        got = run([{"reply": multi}, {"reply": answer('{"instruction": ')}])
        self.assertEqual([h["card"] for h in got["history"]], [False, False])
        self.assertTrue(got["history"][0]["note"].startswith("Several days a week cannot be scheduled yet"))
        self.assertEqual(got["history"][1]["note"], "Schedule not understood; no task was proposed.")
        self.assertEqual(got["posts"], [])


if __name__ == "__main__":
    unittest.main()
