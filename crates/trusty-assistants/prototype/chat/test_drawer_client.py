"""Page-side checks for the drawer, the delegated-tasks panel and the turn activity.

Why: the fifth iteration of MB1796 (#12453) requires that the drawer keeps the
draft and the chat scroll position, that one assistant's brief links never
show under another, that the tasks panel tells unavailable from verified
empty, and that the activity state follows a real turn.
What: runs the page's own script under Node against a stand-in DOM (the
``test_viz_client.py`` approach). ``stub`` mode answers fetch from a
test-only table: three assistants whose tasks answers (and #12865 plans
answers) are a list, a verified empty list and unavailable, and a briefs answer for ``uat`` held back until
after the owner switched away. ``real`` mode points fetch at a running
prototype server and replaces EventSource with a shim over a real streaming
fetch: ``onopen`` fires on the response headers and each SSE block is
dispatched as it arrives, so the activity transitions come from the server's
actual turn (the mock stream, or a console backend whose ask fails).
Limits: the stand-in DOM does no layout; ``test_layout.py`` checks the drawer
in Chrome. Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_drawer_client`` from this directory.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import mock_stream  # noqa: E402
import server  # noqa: E402
from console_backend import BackendError, ConsoleBackend  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None
PAGE = Path(__file__).resolve().parent / "static" / "index.html"
QUESTION = "what is on this week?"

HARNESS = r"""
const fs = require("fs");
const [pagePath, mode, base] = process.argv.slice(2);
const html = fs.readFileSync(pagePath, "utf8");
const code = html.slice(html.lastIndexOf("<script>") + 8, html.lastIndexOf("</script>"));
const transitions = [];
function node(tag, id) {
  const t = { tagName: String(tag).toLowerCase(), children: [], attrs: {}, style: {}, hidden: false, value: "",
    disabled: false, className: "", _text: "", scrollTop: 0, clientHeight: 400, scrollHeight: 3000 };
  t.dataset = id !== "activity" ? {} : new Proxy({}, { set(o, k, v) { if (k === "state") transitions.push(v); o[k] = v; return true; } });
  const p = new Proxy(t, { get(o, k) { if (k in o) return o[k]; if (typeof k === "symbol") return undefined; return () => node("x"); } });
  t.append = (...xs) => xs.forEach((x) => t.children.push(typeof x === "string" ? text(x) : x));
  t.replaceChildren = (...xs) => { t.children = []; t.append(...xs); };
  t.setAttribute = (k, v) => { t.attrs[k] = String(v); };
  t.getAttribute = (k) => t.attrs[k];
  t.classList = { add(c) { t.className = (t.className + " " + c).trim(); },
    remove(c) { t.className = t.className.split(" ").filter((x) => x && x !== c).join(" "); } };
  Object.defineProperty(t, "textContent", {
    get() { return t._text + t.children.map((c) => c.textContent).join(""); },
    set(v) { t.children = []; t._text = String(v); } });
  return p;
}
const text = (s) => ({ tagName: "#text", children: [], textContent: String(s) });
const byId = {};
global.document = { getElementById: (id) => (byId[id] = byId[id] || node("div", id)),
  createElement: (tag) => node(tag), createElementNS: (ns, tag) => node(tag), createTextNode: text };
global.window = global;
const tick = (ms = 20) => new Promise((r) => setTimeout(r, ms));
const walk = (n, f) => { f(n); (n.children || []).forEach((c) => walk(c, f)); };
const links = () => { const out = []; walk(byId["brief-links"], (n) => { if (n.tagName === "a") out.push([n.href, n.textContent, n.target]); }); return out; };
// #12453 (MB183c): the switch is a tab strip; a click on the assistant's tab reaches its delegated handler.
const select = async (aid, ms) => { const tab = byId.assistant.children.find((t) => t.dataset.aid === aid);
  byId.assistant.onclick({ target: { closest: () => tab } }); await tick(ms); };
const out = {};

async function stub() {
  const ASSISTANTS = ["uat", "other", "third", "fourth", "fifth"].map((id) => ({ id, name: id, instructions: "", answering: 0 }));
  const BRIEFS = { uat: [{ id: "brief_" + "a".repeat(16), title: "UAT brief", source: "chat" }],
    other: [{ id: "brief_" + "b".repeat(16), title: "OTHER brief", source: "clips" }], third: [], fourth: [], fifth: [] };
  const TASKS = { uat: { state: "ok", tasks: [{ key: "k1", harness: "tm", at: "t", outcome: "dispatched", title: "Fixture task" }] },
    other: { state: "ok", tasks: [] }, third: { state: "unavailable", reason: "no handoff ledger" },
    fourth: { state: "incomplete", skipped: 3, reason: "only malformed lines" },
    fifth: { state: "ok", skipped: 2, tasks: [{ key: "k2", harness: "tc", at: "t", outcome: "running", title: "Odd task" },
      { key: "k3", harness: "tm", at: "t", outcome: "finished", title: "Done task" },
      { key: "k4", harness: "tm", at: "t", outcome: "pending", title: "Queued task" }] } };
  // #12865: the plans answers — a list, verified empty, unavailable.
  const PLANS = { uat: { state: "ok", source: "console", plans: [{ id: "p1", title: "Monthly report", next_run_local: "2027-01-01T09:00:00-05:00",
      cadence: "monthly on day 1 at 09:00", tz: "America/New_York", state: "active" }] },
    other: { state: "ok", source: "console", plans: [] }, third: { state: "unavailable", reason: "console plans: HTTP 503: ta_missing" },
    fourth: { state: "ok", plans: [] }, fifth: { state: "ok", plans: [] } };
  let holdUat = false;
  global.EventSource = function () { this.addEventListener = () => {}; this.close = () => {}; };
  global.fetch = async (url) => {
    const m = /\/api\/assistants\/([^/]+)\/(chat\/history|briefs|tasks|plans)$/.exec(url);
    let body = { mode: "console", backend: "fixture", default: "uat", assistants: ASSISTANTS };
    if (m && m[2] === "chat/history") body = { backend: "fixture", turns: [] };
    if (m && m[2] === "briefs") { if (m[1] === "uat" && holdUat) await tick(80); body = { briefs: BRIEFS[m[1]] }; }
    if (m && m[2] === "tasks") body = TASKS[m[1]];
    if (m && m[2] === "plans") body = PLANS[m[1]];
    return { ok: true, json: async () => body };
  };
  new Function(code)();
  await tick();
  byId.events.scrollTop = 240;
  byId.text.value = "half-written draft";
  byId["drawer-toggle"].onclick();
  await tick();
  const snap = () => ({ draft: byId.text.value, scroll: byId.events.scrollTop, expanded: byId["drawer-toggle"].attrs["aria-expanded"],
    open: byId.drawer.className.includes("open"), inert: byId.drawer.inert });
  out.opened = snap();
  byId["drawer-toggle"].onclick();
  await tick();
  out.closed = snap();
  byId["drawer-toggle"].onclick();
  await tick();
  out.uat = { links: links(), tasks: byId.tasks.textContent, tasks_state: byId.tasks.dataset.state, placeholder: byId.text.placeholder,
    plans: byId.plans.textContent, plans_state: byId.plans.dataset.state };
  await select("other");
  out.other_placeholder = byId.text.placeholder;
  out.other = { links: links(), tasks: byId.tasks.textContent, tasks_state: byId.tasks.dataset.state,
    plans: byId.plans.textContent, plans_state: byId.plans.dataset.state };
  await select("third");
  out.third = { links: links(), tasks: byId.tasks.textContent, tasks_state: byId.tasks.dataset.state,
    plans: byId.plans.textContent, plans_state: byId.plans.dataset.state };
  const dets = []; let outside = [];
  walk(byId.tasks, (n) => { if (n.tagName === "details") dets.push(n); });
  const inside = new Set(); dets.forEach((d) => walk(d, (n) => inside.add(n)));
  walk(byId.tasks, (n) => { if (!inside.has(n) && n.tagName === "div" && n.children.length === 0 || (!inside.has(n) && n.tagName === "div" && n._text)) outside.push(n._text); });
  out.third.details = dets.map((d) => ({ open: ("open" in d && d.open === true) || "open" in d.attrs, text: d.textContent }));
  out.third.outside = outside.join("|");
  for (const aid of ["fourth", "fifth"]) { await select(aid); out[aid] = { tasks: byId.tasks.textContent, tasks_state: byId.tasks.dataset.state }; }
  // uat's briefs answer is held back; the owner switches to other before it lands.
  holdUat = true;
  await select("uat", 0);
  await select("other", 150);
  out.race = { links: links() };
}

async function real() {
  // #13159: a browser sends the page's Origin on a POST; Node's fetch does not, so add it.
  global.fetch = (url, opts) => globalThis.realFetch(base + url,
    opts && opts.method === "POST" ? { ...opts, headers: { ...(opts.headers || {}), Origin: base } } : opts);
  global.EventSource = function (url) {
    const self = this; this.l = {}; this.closed = false;
    this.addEventListener = (k, f) => { self.l[k] = f; };
    this.close = () => { self.closed = true; };
    (async () => {
      let r;
      try { r = await globalThis.realFetch(base + url); } catch (e) { if (self.onerror) self.onerror(e); return; }
      if (!r.ok) { if (self.onerror) self.onerror(); return; }
      if (self.onopen) self.onopen();
      const reader = r.body.getReader(), dec = new TextDecoder();
      let buf = "";
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        buf += dec.decode(value, { stream: true });
        let i;
        while ((i = buf.indexOf("\n\n")) >= 0) {
          const f = {};
          buf.slice(0, i).split("\n").forEach((ln) => { const k = ln.indexOf(": "); f[ln.slice(0, k)] = ln.slice(k + 2); });
          buf = buf.slice(i + 2);
          if (!self.closed && self.l[f.event]) self.l[f.event]({ data: f.data });
        }
      }
      if (!self.closed && self.onerror) self.onerror();
    })();
  };
  new Function(code)();
  // The first assistant is selected once the list answers; a console list can take a while.
  for (let i = 0; i < 200 && !(byId.activity && byId.activity.dataset.state); i++) await tick(50);
  byId.text.value = process.argv[5];
  byId.compose.onsubmit({ preventDefault() {} });
  for (let i = 0; i < 300 && !["finished", "failed"].includes(byId.activity.dataset.state); i++) await tick(50);
  out.transitions = transitions;
  out.detail = byId.activity.textContent;
}

globalThis.realFetch = globalThis.fetch;
(mode === "stub" ? stub() : real()).then(() => console.log(JSON.stringify(out)), (e) => { console.error(e); process.exit(1); });
"""


def run_page(mode: str, base: str = "", question: str = QUESTION) -> dict:
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(HARNESS)
        run = subprocess.run(
            ["node", str(script), str(PAGE), mode, base, question],
            capture_output=True, text=True, timeout=60, check=False,
        )
    assert run.returncode == 0, run.stderr
    return json.loads(run.stdout.strip().splitlines()[-1])


def dedupe(states: list[str]) -> list[str]:
    return [s for i, s in enumerate(states) if i == 0 or states[i - 1] != s]


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class DrawerClientTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.got = run_page("stub")

    def test_drawer_keeps_the_draft_and_the_scroll_position(self) -> None:
        for step, expanded in (("opened", "true"), ("closed", "false")):
            g = self.got[step]
            self.assertEqual(g["draft"], "half-written draft", step)
            self.assertEqual(g["scroll"], 240, step)
            self.assertEqual(g["expanded"], expanded, step)
            self.assertEqual(g["open"], expanded == "true", step)
            self.assertEqual(g["inert"], expanded == "false", step)

    def test_brief_links_belong_to_the_selected_assistant_only(self) -> None:
        a, b = "/assistants/uat/briefs/brief_" + "a" * 16, "/assistants/other/briefs/brief_" + "b" * 16
        self.assertEqual(self.got["uat"]["links"], [[a, "UAT brief", "_blank"]])
        self.assertEqual(self.got["other"]["links"], [[b, "OTHER brief", "_blank"]])
        self.assertEqual(self.got["third"]["links"], [])
        self.assertEqual(self.got["race"]["links"], [[b, "OTHER brief", "_blank"]], "a late uat answer painted over other")

    def test_tasks_panel_tells_list_empty_and_unavailable_apart(self) -> None:
        self.assertEqual(self.got["uat"]["tasks_state"], "list")
        self.assertIn("Fixture task · tm · dispatched", self.got["uat"]["tasks"])
        self.assertEqual(self.got["other"]["tasks_state"], "empty")
        self.assertIn("No delegated tasks", self.got["other"]["tasks"])
        self.assertEqual(self.got["third"]["tasks_state"], "unavailable")
        self.assertNotIn("No delegated tasks", self.got["third"]["tasks"])

    def test_plans_list_tells_list_empty_and_unavailable_apart(self) -> None:
        # #12865: title, next run, cadence, zone and state, from the console's plan route.
        self.assertEqual(self.got["uat"]["plans_state"], "list")
        self.assertIn("Monthly report \u00b7 next 2027-01-01T09:00:00-05:00 \u00b7 monthly on day 1 at 09:00"
                      " \u00b7 America/New_York \u00b7 active", self.got["uat"]["plans"])
        self.assertIn("source: console route", self.got["uat"]["plans"])
        self.assertEqual(self.got["other"]["plans_state"], "empty")
        self.assertIn("No scheduled plans", self.got["other"]["plans"])
        self.assertEqual(self.got["third"]["plans_state"], "unavailable")
        self.assertIn("Scheduled plans unavailable", self.got["third"]["plans"])
        self.assertNotIn("No scheduled plans", self.got["third"]["plans"])

    def test_placeholder_is_one_line_with_the_name_and_the_hint_is_the_title(self) -> None:
        html = PAGE.read_text()
        tag = re.search(r"<textarea[^>]*id=\"text\"[^>]*>", html).group(0)
        title = re.search(r'title="([^"]*)"', tag)
        self.assertIsNotNone(title, "the keyboard hint belongs in the field's title")
        self.assertIn("Shift+Enter", title.group(1))
        self.assertNotIn("placeholder=\"Message the assistant (", tag)
        for key, name in (("uat", "uat"), ("other_placeholder", "other")):
            ph = self.got["uat"]["placeholder"] if key == "uat" else self.got[key]
            self.assertEqual(ph, "Message " + name + "\u2026")
            self.assertNotIn("Enter", ph)
            self.assertNotIn("\n", ph)

    def test_unavailable_shows_an_owner_line_and_the_reason_only_in_closed_details(self) -> None:
        third = self.got["third"]
        self.assertEqual(third["tasks_state"], "unavailable")
        self.assertIn("Harness status unavailable on this test stack", third["outside"])
        self.assertNotIn("no handoff ledger", third["outside"])
        self.assertEqual(len(third["details"]), 1)
        self.assertFalse(third["details"][0]["open"], "details must start collapsed")
        self.assertIn("no handoff ledger", third["details"][0]["text"])

    def test_incomplete_record_is_labelled_never_empty(self) -> None:
        self.assertEqual(self.got["fourth"]["tasks_state"], "incomplete")
        self.assertEqual(self.got["fourth"]["tasks"], "Delegated tasks: incomplete record (3 lines unreadable)")
        self.assertNotIn("No delegated tasks", self.got["fourth"]["tasks"])

    def test_skipped_lines_note_and_dispatch_state_only(self) -> None:
        got = self.got["fifth"]["tasks"]
        self.assertEqual(self.got["fifth"]["tasks_state"], "list")
        self.assertIn("Queued task · tm · pending", got)
        self.assertIn("Odd task · tc · status unavailable", got)
        self.assertIn("Done task · tm · status unavailable", got)
        self.assertIn("2 unreadable", got)
        for word in ("running", "finished", "No delegated tasks"):
            self.assertNotIn(word, got)


class FailingAsk(ConsoleBackend):
    """Test-only console: lists ``uat``, has no turns, and every ask fails."""

    def list_ids(self) -> list[str]:
        return ["uat"]

    def turns(self, limit: int = 50, instance: str = "uat") -> list[dict[str, str]]:
        return []

    def ask(self, question: str, instance: str = "uat", key: str | None = None,
            thread_key: str | None = None, thread: str | None = None) -> str:  # #12453: the real ask's signature
        raise BackendError("console ask: fixture failure")


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ActivityTests(unittest.TestCase):
    def serve(self, backend: ConsoleBackend | None) -> str:
        srv = server.make_server(port=0, delay=0.02, backend=backend)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        return "http://127.0.0.1:%d" % srv.server_address[1]

    def test_activity_follows_a_real_mock_turn(self) -> None:
        got = run_page("real", self.serve(None))
        expected = ["idle", "waiting", "working"]
        for step in mock_stream.SCRIPT:
            expected.append("replying" if isinstance(step, mock_stream.Text) else "working")
        expected.append("finished")
        self.assertEqual(dedupe(got["transitions"]), dedupe(expected))
        self.assertEqual(got["detail"], "finished")

    def test_activity_shows_a_failed_console_turn(self) -> None:
        got = run_page("real", self.serve(FailingAsk(port=1)))
        self.assertEqual(dedupe(got["transitions"]), ["idle", "waiting", "working", "failed"])
        self.assertEqual(got["detail"], "failed · backend failure")


if __name__ == "__main__":
    unittest.main(verbosity=2)
