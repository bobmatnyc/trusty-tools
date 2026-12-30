"""The live step row under a submitted prompt (#14098).

Why: the web chat showed a turn's steps only as a count in a fold and a line
in the More menu, and the native apps use a second copy of the step words.
What: ``TableTests`` compares the page's ``STEP_TABLE`` with the native apps'
``StepTable.swift`` and runs the shared name cases
(``tests/fixtures/step_cases.json``) through the page's lookup under Node.
``RowClientTests`` runs the page script against the stand-in DOM of
``test_live_parity_client`` and fires stream events: order, many steps, an
unknown tool, a failure, a stop, a lost stream and no events; it then reads each
turn's "Worked for" fold after the turn. ``RowBrowserTests``
sends one message in headless Chrome at 390 px against a fake console that
holds the turn open after 31 steps, and measures the row.
Skipped where Node, Chrome or the native sources are absent.
Run: ``python3 -m unittest -v test_step_row`` from this directory.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any

import console_backend
import server
from test_layout import chrome
from test_live_parity_client import REMOVABLE
from test_live_steps import StepConsole, StepHandler
from test_stop_browser import PROBE_HEAD, ProbeHandler
from test_threads_client import HARNESS, PAGE

ROOT = Path(__file__).resolve().parents[4]
SWIFT = ROOT / "assistants-app-native" / "Sources" / "TrustyDesktop" / "StepTable.swift"
CASES = ROOT / "crates" / "trusty-assistants" / "tests" / "fixtures" / "step_cases.json"


def between(text: str, start: str, end: str) -> str:
    return text.split(start, 1)[1].split(end, 1)[0]


def page_table() -> list[dict[str, Any]]:
    block = between(PAGE.read_text(encoding="utf-8"), "// step-table:begin", "// step-table:end")
    return json.loads(between(block, "const STEP_TABLE = ", "];") + "]")


def node(script: str, *args: str) -> Any:
    with tempfile.TemporaryDirectory() as d:
        file = Path(d) / "run.js"
        file.write_text(script, encoding="utf-8")
        run = subprocess.run(["node", str(file), *args], capture_output=True, text=True, timeout=60)
    if run.returncode != 0:
        raise AssertionError(run.stderr)
    return json.loads(run.stdout.strip().splitlines()[-1])


class TableTests(unittest.TestCase):
    @unittest.skipUnless(SWIFT.exists(), "the native sources are not in this tree")
    def test_the_page_and_the_native_apps_have_the_same_table(self) -> None:
        swift = json.loads(between(SWIFT.read_text(encoding="utf-8"), 'static let json = #"""', '"""#'))
        self.assertEqual(page_table(), swift)

    @unittest.skipUnless(shutil.which("node"), "node is not installed")
    def test_the_shared_cases_give_the_shared_words_and_every_icon_is_inlined(self) -> None:
        words = between(PAGE.read_text(encoding="utf-8"), "// step-table:begin", "// step-words:end")
        cases = json.loads(CASES.read_text(encoding="utf-8"))
        got = node(words + "\nconst cases = " + json.dumps(cases) + """;
          console.log(JSON.stringify({ rows: cases.map((c) => stepWordsFor(c.kind, c.name)),
            missing: STEP_TABLE.filter((r) => !(LUCIDE[r.lucide] || []).length).map((r) => r.key) }));""")
        self.assertEqual([(r["key"], r["label"]) for r in got["rows"]], [(c["key"], c["label"]) for c in cases])
        self.assertEqual(got["missing"], [])


STEPS = r"""
  const find = (n, f) => { let hit = null; const w = (x) => { if (!hit && f(x)) hit = x; (x.children || []).forEach(w); }; w(n); return hit; };
  const all = (n, f) => { const hits = []; const w = (x) => { if (f(x)) hits.push(x); (x.children || []).forEach(w); }; w(n); return hits; };
  const thread = () => byId.events.children.find((t) => t.dataset.assistant === "uat");
  const rows = () => all(thread(), (x) => x.className === "step-row");
  const look = () => rows().map((r) => ({ trail: r.children[0].children.map((s) => s.attrs["aria-label"]),
    now: r.children[1].textContent, state: r.children[1].dataset.state, live: r.attrs["aria-live"] || null }));
  const folds = () => all(thread(), (x) => x.tagName === "details").map((f) => f.children[1].children.map((li) => li.textContent));
  const send = async (s) => { byId.text.value = s; byId.compose.onsubmit({ preventDefault() {} }); };
  const last = () => sources[sources.length - 1];
  const realFetch = global.fetch;

  // The row is under the prompt before the server answers the send.
  let release = null;
  global.fetch = (url, opts) => /chat\/turn$/.test(url) ? new Promise((r) => { release = () => r(realFetch(url, opts)); }) : realFetch(url, opts);
  await send("first"); await tick();
  out.sending = look();
  out.under_prompt = thread().children.map((n) => n.className);
  release(); await tick();
  global.fetch = realFetch;
  out.no_events = look();
  out.in_entry = thread().children[thread().children.length - 1].children[0].className;
  const es = last();
  await fire(es, "inference", { state: "running", text: "SECRET" });
  out.thinking = look();
  await fire(es, "inference", { state: "done", ms: 5 });
  await fire(es, "tool", { state: "running", name: "gmail_read", args: "SECRET" });
  await fire(es, "tool", { state: "done", name: "gmail_read", result: "SECRET" });
  await fire(es, "tool", { state: "running", name: "someone@example.com" });
  await fire(es, "tool", { state: "failed", name: "someone@example.com" });
  out.failed_step = look();
  await fire(es, "tool", { state: "running", name: "list_open_orders" });
  await fire(es, "delegation", { agent: "SECRET", text: "SECRET" });
  out.order = look();
  await fire(es, "tool", { state: "done", name: "list_open_orders" });
  await fire(es, "chunk", { text: "Answer." });
  out.reply = look();
  await fire(es, "done", {}); await tick();
  out.done = look();

  // The fold after the turn: two tools open at once, a failed one, and names that are never shown.
  await send("fold"); await tick();
  await fire(last(), "tool", { state: "running", name: "gmail_read" });
  await fire(last(), "tool", { state: "running", name: "web_search" });
  await fire(last(), "tool", { state: "done", name: "gmail_read", ms: 4000 });
  out.one_open = folds().pop();
  await fire(last(), "tool", { state: "failed", name: "web_search", ms: 7000 });
  for (const name of ["host.example.com", "thread_1234567890"]) {
    await fire(last(), "tool", { state: "running", name }); await fire(last(), "tool", { state: "done", name });
  }
  await fire(last(), "delegation", { state: "running", agent: "qa", text: "check it" });
  await fire(last(), "delegation", { state: "failed", agent: "qa", text: "check it" });
  await fire(last(), "chunk", { text: "Answer." }); await fire(last(), "done", {}); await tick();
  out.fold = folds().pop();

  // The server ends a lost console ask's open step as ended, then sends the failure.
  await send("console lost"); await tick();
  await fire(last(), "tool", { state: "running", name: "gmail_read" });
  await fire(last(), "tool", { state: "ended", name: "gmail_read" });
  await fire(last(), "failure", { error: "synthetic" }); await fire(last(), "done", {}); await tick();
  out.console_lost_fold = folds().pop();

  // Many steps stay in one row.
  await send("second"); await tick();
  for (let i = 0; i < 30; i++) { await fire(last(), "tool", { state: "running", name: "web_search" }); await fire(last(), "tool", { state: "done", name: "web_search" }); }
  await fire(last(), "tool", { state: "running", name: "search_docs" });
  out.many = look();
  await fire(last(), "failure", { error: "synthetic" }); await fire(last(), "done", {}); await tick();
  out.failed = look();

  // Stop, then a saved state: the row says so and goes. A lost stream says it reads the saved reply.
  const saved = (state) => async (url, opts) => /\/threads\/thr_1+$/.test(url)
    ? { ok: true, status: 200, json: async () => ({ ...THREAD, turns: [{ turn_id: turnId, text: "q", reply: "", state }] }) }
    : realFetch(url, opts);
  let turnId = "";
  for (const how of ["stop", "lost"]) {
    await send(how); await tick();
    turnId = last().url.split("/").pop();
    await fire(last(), "tool", { state: "running", name: "gmail_read" });
    global.fetch = saved("open");
    if (how === "stop") byId["stop-btn"].onclick(); else await last().drop();
    await tick();
    out[how] = look();
    global.fetch = saved("interrupted");
    await new Promise((r) => setTimeout(r, 1200));
    out[how + "_end"] = look();
    out[how + "_fold"] = folds().pop();
    global.fetch = realFetch;
  }

  // A refused send leaves no row.
  global.fetch = async (url, opts) => /chat\/turn$/.test(url) ? { ok: false, status: 503, json: async () => ({ error: "down" }) } : realFetch(url, opts);
  await send("refused"); await tick();
  out.refused = look();
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class RowClientTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        marker = "  console.log(JSON.stringify(out));"
        # An appended node leaves its old parent, as in a browser.
        moving = REMOVABLE[1].replace("c.parent = p;", "if (c.parent && c.parent !== p && c.remove) c.remove(); c.parent = p;")
        head = HARNESS[: HARNESS.index("  out.before = ")].replace(REMOVABLE[0], moving)
        cls.got = node(head + STEPS + HARNESS[HARNESS.index(marker):], str(PAGE))

    def one(self, key: str) -> dict[str, Any]:
        self.assertEqual(len(self.got[key]), 1, f"{key}: one row")
        return self.got[key][0]

    def test_the_row_is_under_the_prompt_from_the_send_and_says_only_what_is_known(self) -> None:
        self.assertEqual(self.one("sending")["now"], "Sending")
        self.assertEqual(self.got["under_prompt"][-2:], ["ev owner", "step-row"])
        self.assertEqual(self.one("no_events"), {"trail": [], "now": "Waiting for a reply", "state": "running", "live": None})
        self.assertEqual(self.got["in_entry"], "step-row", "above the reply text")
        self.assertEqual(self.one("thinking")["now"], "Thinking")

    def test_steps_show_in_order_with_an_unknown_tool_and_a_failed_step(self) -> None:
        failed = self.one("failed_step")
        self.assertEqual(failed["trail"], ["Thinking, done", "Reading mail, done"])
        self.assertEqual((failed["now"], failed["state"]), ("Using a tool failed", "failed"))
        order = self.one("order")
        self.assertEqual(order["trail"], ["Thinking, done", "Reading mail, done", "Using a tool failed", "List open orders, running"])
        self.assertEqual(order["now"], "Delegating work")
        reply = self.one("reply")
        self.assertEqual((len(reply["trail"]), reply["now"]), (5, "Writing the reply"))

    def test_many_steps_keep_the_newest_named(self) -> None:
        many = self.one("many")
        self.assertEqual((len(many["trail"]), many["now"]), (30, "Searching documents"))

    def test_no_row_is_left_after_the_turn_ends_fails_stops_or_is_refused(self) -> None:
        self.assertEqual((self.one("stop")["now"], self.one("stop")["trail"]), ("Stopping", ["Reading mail, ended"]))
        self.assertEqual(self.one("lost")["now"], "Checking the saved reply")
        for key in ("done", "failed", "stop_end", "lost_end", "refused"):
            self.assertEqual(self.got[key], [], key)

    def test_the_fold_after_the_turn_shows_each_steps_own_end_in_the_rows_words(self) -> None:
        self.assertEqual(self.got["one_open"], ["Reading mail \u00b7 done \u00b7 4s", "Searching the web \u00b7 running (content hidden)"])
        self.assertEqual(self.got["fold"], [
            "Reading mail \u00b7 done \u00b7 4s", "Searching the web \u00b7 failed \u00b7 7s", "Using a tool \u00b7 done",
            "Using a tool \u00b7 done", "Delegating work \u00b7 failed \u00b7 to qa \u00b7 check it"])
        for key in ("stop_fold", "lost_fold", "console_lost_fold"):
            self.assertEqual(self.got[key], ["Reading mail \u00b7 ended"], key)

    def test_no_private_text_reaches_a_row(self) -> None:
        self.assertNotIn("SECRET", json.dumps(self.got))
        self.assertNotIn("someone", json.dumps(self.got).lower())


PROBE = PROBE_HEAD.replace("width:1000px;height:900px", "width:390px;height:800px") + r"""
const box = (n) => { const r = n.getBoundingClientRect(); return { top: r.top, bottom: r.bottom, left: r.left, right: r.right, h: r.height }; };
addEventListener("load", () => finish(async () => {
  await ready();
  await sendText("a synthetic question");
  await until("the last step", () => D().querySelector(".step-now") && D().querySelector(".step-now").textContent === "Searching documents");
  const row = D().querySelector(".step-row"), trail = row.querySelector(".step-trail"), now = row.querySelector(".step-now"), own = D().querySelector(".ev.owner");
  out.rows = D().querySelectorAll(".step-row").length;
  out.row = box(row); out.now = box(now); out.own = box(own);
  out.label_whole = now.lastChild.scrollWidth <= now.lastChild.clientWidth;
  out.trail = { count: trail.children.length, at_end: trail.scrollLeft + trail.clientWidth >= trail.scrollWidth - 2, scrolls: trail.scrollWidth > trail.clientWidth };
  out.page_overflow = D().documentElement.scrollWidth - W().innerWidth;
  out.fold = W().getComputedStyle(D().querySelector(".ev.streaming .work")).display;
  D().documentElement.style.fontSize = "32px"; // large text
  out.large = box(row); out.large_overflow = D().documentElement.scrollWidth - W().innerWidth;
  D().documentElement.style.fontSize = "";
  $("stop-btn").click();
  await until("the turn to settle", () => $("stop-btn").hidden && !$("send").disabled);
  out.after = D().querySelectorAll(".step-row").length;
}));
</script></body></html>"""


class ListingHandler(StepHandler):
    """The step console plus the instance list the page reads first."""

    def do_GET(self) -> None:  # noqa: N802
        data = json.dumps({"instances": [{"id": "uat"}]}).encode()
        self.send_response(200 if self.path == "/api/console/assistants" else 404)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def many_steps() -> list[dict[str, Any]]:
    names = ["gmail_search", "gmail_read", "own_calendar", "get_weather", "slack_search"] * 6
    done = [{"kind": "tool", "state": s, "name": n, "at_ms": 1} for n in names for s in ("running", "done")]
    return [*done, {"kind": "tool", "state": "running", "name": "search_docs", "at_ms": 2}]


@unittest.skipUnless(chrome(), "Chrome is not installed")
class RowBrowserTests(unittest.TestCase):
    def test_thirty_one_steps_are_one_line_at_phone_width_and_stop_removes_it(self) -> None:
        fake = StepConsole()
        fake.RequestHandlerClass = ListingHandler
        fake.steps, fake.final, fake.hold = many_steps(), None, True
        threading.Thread(target=fake.serve_forever, daemon=True).start()
        self.addCleanup(fake.server_close)
        self.addCleanup(fake.shutdown)
        with tempfile.TemporaryDirectory(prefix="ta-step-row-", ignore_cleanup_errors=True) as d:
            srv = server.make_server(port=0, delay=0.0, run_dir=Path(d) / "run",
                                     backend=console_backend.ConsoleBackend(port=fake.server_address[1]))
            srv.RequestHandlerClass = ProbeHandler
            ProbeHandler.probe, ProbeHandler.console, ProbeHandler.record = PROBE, None, {}
            ProbeHandler.got = threading.Event()
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            browser = subprocess.Popen(
                [str(chrome()), "--headless=new", "--disable-gpu", "--no-first-run", "--no-default-browser-check",
                 "--use-mock-keychain", "--password-store=basic", "--disable-extensions", f"--user-data-dir={d}/profile",
                 "--window-size=600,900", f"http://127.0.0.1:{srv.server_address[1]}/probe.html"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                self.assertTrue(ProbeHandler.got.wait(60), "the probe never reported")
            finally:
                browser.terminate()
                browser.wait(10)
                srv.shutdown()
                srv.server_close()
        got = dict(ProbeHandler.record)
        self.assertNotIn("error", got)
        self.assertEqual((got["rows"], got["fold"], got["after"]), (1, "none", 0))
        self.assertLessEqual(got["row"]["h"], 30, "one line")
        self.assertGreaterEqual(got["row"]["top"], got["own"]["bottom"])
        self.assertLess(got["row"]["top"] - got["own"]["bottom"], 40, "directly under the prompt")
        self.assertTrue(got["label_whole"])
        self.assertLessEqual(got["now"]["right"], 390)
        self.assertEqual(got["trail"], {"count": 30, "at_end": True, "scrolls": True})
        self.assertLessEqual((got["page_overflow"], got["large_overflow"]), (0, 0))
        self.assertLessEqual(got["large"]["h"], 60, "one line with large text")


if __name__ == "__main__":
    unittest.main(verbosity=2)
