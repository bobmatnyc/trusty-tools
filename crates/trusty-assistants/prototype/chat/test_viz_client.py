"""Page-side checks for the inline visualization (#12453, MB1796 fourth iteration).

Why: the viz must land under its own turn in its own assistant's thread, must
not hold the composer, must fall back to "chart unavailable" with the text
kept, and must never turn answer text into markup.
What: runs the page's own script under Node against a recording stand-in DOM,
fetch and EventSource (the ``test_status_switch.py`` approach). Turn 1 stays
on ``uat``; turn 2's viz arrives after the owner switched to ``other``; turn 3
carries undrawable data. Labels and cells carry script-like text. Skipped
when ``node`` is not installed.

Run: ``python3 -m unittest -v test_viz_client`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

PAGE = Path(__file__).resolve().parent / "static" / "index.html"

HARNESS = r"""
const fs = require("fs");
const html = fs.readFileSync(process.argv[2], "utf8");
const code = html.slice(html.lastIndexOf("<script>") + 8, html.lastIndexOf("</script>"));
let innerHTMLWrites = 0;
function node(tag, ns) {
  const t = { tagName: String(tag).toLowerCase(), ns: ns || "", children: [], attrs: {}, dataset: {}, style: {},
    hidden: false, value: "", disabled: false, className: "", _text: "" };
  const p = new Proxy(t, {
    get(o, k) { if (k in o) return o[k]; if (typeof k === "symbol") return undefined; return () => node("x"); },
    set(o, k, v) { if (k === "innerHTML") innerHTMLWrites++; o[k] = v; return true; },
  });
  t.append = (...xs) => xs.forEach((x) => t.children.push(typeof x === "string" ? text(x) : x));
  t.replaceChildren = (...xs) => { t.children = []; t.append(...xs); };
  t.setAttribute = (k, v) => { t.attrs[k] = String(v); };
  t.classList = { add(c) { t.className += " " + c; },
    remove(c) { t.className = t.className.split(" ").filter((x) => x !== c).join(" "); } };
  Object.defineProperty(t, "textContent", {
    get() { return t._text + t.children.map((c) => c.textContent).join(""); },
    set(v) { t.children = []; t._text = String(v); } });
  return p;
}
const text = (s) => ({ tagName: "#text", children: [], textContent: String(s) });
const byId = {};
global.document = { getElementById: (id) => (byId[id] = byId[id] || node("div")),
  createElement: (tag) => node(tag), createElementNS: (ns, tag) => node(tag, ns), createTextNode: text };
global.window = global;
const sources = [];
global.EventSource = function (url) { this.url = url; this.l = {}; sources.push(this); };
EventSource.prototype.addEventListener = function (k, f) { this.l[k] = f; };
EventSource.prototype.close = function () {};
const EVIL = "<script>alert(1)</script>";
const histViz = { kind: "table", title: "", columns: ["name", EVIL], rows: [[EVIL, "1"]], source: "fixture" };
const RAW = "HIST takeaway\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nSource: s";
const histOk = { kind: "table", title: "", columns: ["a", "b"], rows: [["1", "2"]], source: "s", text: "HIST takeaway" };
const histBad = { kind: "table", title: "", columns: ["1","2","3","4","5","6","7","8","9"], rows: [["1"]], source: "s", text: "HIST takeaway" };
let turnN = 0;
// #12453: uat's saved thread holds three answered turns; other has no thread (an untitled one opens).
const SAVED = { id: "thr_" + "1".repeat(16), assistant: "uat", name: "Saved", name_source: "model", project: "p", updated: 1,
  turns: [{ turn_id: "h1", at: 1, text: "q", attachments: [], reply: "a", viz: histViz, state: "done" },
    { turn_id: "h2", at: 2, text: "q", attachments: [], reply: RAW, viz: histOk, state: "done" },
    { turn_id: "h3", at: 3, text: "q", attachments: [], reply: RAW, viz: histBad, state: "done" }] };
global.fetch = async (url, opts) => {
  let body;
  if (url.startsWith("/api/threads?assistant=")) body = { threads: url.endsWith("=uat") ? [SAVED] : [] };
  else if (url === "/api/assistants/uat/threads/" + SAVED.id) body = SAVED;
  else if (/chat\/turn/.test(url)) body = { turn_id: "T" + (++turnN), attachments: [] };
  else body = { mode: "console", backend: "console", default: "uat",
    assistants: [{ id: "uat", name: "Uat", instructions: "", answering: 0 }, { id: "other", name: "Other", instructions: "", answering: 0 }] };
  return { ok: true, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 20));
const walk = (n, f) => { f(n); (n.children || []).forEach((c) => walk(c, f)); };
const thread = (aid) => byId.events.children.find((t) => t.dataset.assistant === aid);
const figures = (aid) => { const out = []; walk(thread(aid), (n) => { if (n.tagName === "figure") out.push(n); }); return out; };
const fire = (src, k, d) => src.l[k]({ data: JSON.stringify(d) });
// #12453 (MB183c): the switch is a tab in bar 1; the dropdown's onchange is gone.
const select = async (aid) => {
  const tab = byId.assistant.children.find((t) => t.dataset.aid === aid);
  if (!tab) throw new Error("no tab for " + aid);
  byId.assistant.onclick({ target: { closest: () => tab } }); await tick();
};
const shown = () => ({ name: byId["ab-name"].textContent, other_hidden: !!(thread("other") || {}).hidden });
const sendTurn = async (q) => { byId.text.value = q; byId.compose.onsubmit({ preventDefault() {} }); await tick(); return sources[sources.length - 1]; };
const out = {};
(async () => {
  new Function(code)();
  await tick();
  out.history_figures = figures("uat").length;
  // Turn 1 on uat: chunk, viz, done back to back; the composer frees up before the draw.
  let es = await sendTurn("chart please");
  fire(es, "chunk", { text: "Here it is." });
  fire(es, "viz", { kind: "bar", title: EVIL, labels: ["<img src=x onerror=alert(1)>", "b"], values: [2, 3], source: EVIL });
  fire(es, "done", {});
  out.send_enabled_at_done = byId.send.disabled === false;
  out.drawn_before_tick = figures("uat").length - out.history_figures;
  byId.text.value = "draft kept";
  await tick();
  out.drawn_after_tick = figures("uat").length - out.history_figures;
  out.draft = byId.text.value;
  // Turn 2 on uat; the owner switches to other before the viz arrives.
  byId.text.value = "";
  es = await sendTurn("a table please");
  fire(es, "chunk", { text: "Second." });
  out.before_switch = shown();
  await select("other");
  out.after_switch = shown();
  fire(es, "viz", { kind: "table", title: "", columns: ["c"], rows: [[EVIL]], source: "s" });
  fire(es, "done", {});
  await tick();
  out.other_figures = figures("other").length;
  await select("uat");
  // Turn 3: undrawable data keeps the text and shows the fallback.
  es = await sendTurn("broken");
  fire(es, "chunk", { text: "Text survives." });
  fire(es, "viz", { kind: "bar", labels: ["a"], values: ["two"] });
  fire(es, "done", {});
  await tick();
  const figs = figures("uat");
  out.uat_figures = figs.length;
  out.last_figure = figs[figs.length - 1].textContent;
  out.uat_text = thread("uat").textContent;
  const bubbles = () => { const b = []; walk(thread("uat"), (n) => { if (n.className === "bubble") b.push(n.textContent); }); return b; };
  out.history_bubbles = bubbles().filter((t) => t.includes("HIST"));
  const lastFigure = () => { const f = figures("uat"); return f[f.length - 1].textContent; };
  const lastBubble = () => { const b = bubbles(); return b[b.length - 1]; };
  // Turn 4: a table drawn from the answer is shown once; the text keeps the takeaway only.
  es = await sendTurn("table please");
  fire(es, "chunk", { text: RAW });
  out.table_before_viz = lastBubble();
  fire(es, "viz", { ...histOk });
  fire(es, "done", {});
  await tick();
  out.table_drawn = { text: lastBubble(), figure: lastFigure() };
  // Turn 5: the draw fails (too many columns); the raw text, table included, stays.
  es = await sendTurn("broken table");
  fire(es, "chunk", { text: RAW });
  fire(es, "viz", { ...histBad });
  fire(es, "done", {});
  await tick();
  out.table_failed = { text: lastBubble(), figure: lastFigure() };
  // Turn 6: a fenced-block viz carries no text; the chunk is unchanged.
  es = await sendTurn("fenced");
  fire(es, "chunk", { text: "Fenced takeaway." });
  fire(es, "viz", { kind: "bar", title: "", labels: ["a"], values: [1], source: "s" });
  fire(es, "done", {});
  await tick();
  out.fenced = lastBubble();
  let scripts = 0, svg = 0;
  walk(byId.events, (n) => { if (n.tagName === "script") scripts++; if (n.tagName === "svg" && n.ns) svg++; });
  out.script_elements = scripts;
  out.svg_elements = svg;
  out.inner_html_writes = innerHTMLWrites;
  console.log(JSON.stringify(out));
})();
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class VizClientTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(HARNESS)
            run = subprocess.run(
                ["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=30, check=False
            )
        assert run.returncode == 0, run.stderr
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_viz_never_holds_the_composer(self) -> None:
        self.assertTrue(self.got["send_enabled_at_done"])
        self.assertEqual(self.got["drawn_before_tick"], 0, "drawn after the text turn finished")
        self.assertEqual(self.got["drawn_after_tick"], 1)
        self.assertEqual(self.got["draft"], "draft kept")

    def test_switch_never_shows_another_assistants_viz(self) -> None:
        # #12453: the switch must happen, or "no figure in other" holds trivially.
        self.assertEqual(self.got["before_switch"]["name"], "Uat")
        self.assertEqual(self.got["after_switch"], {"name": "Other", "other_hidden": False}, "the tab switch did not switch")
        self.assertEqual(self.got["history_figures"], 3, "saved thread turns redraw their viz")
        self.assertEqual(self.got["other_figures"], 0)
        self.assertEqual(self.got["uat_figures"], 6, "history + turns 1, 2 and 3, all in uat's thread")

    def test_undrawable_viz_keeps_text_and_shows_fallback(self) -> None:
        self.assertEqual(self.got["last_figure"], "chart unavailable")
        self.assertIn("Text survives.", self.got["uat_text"])

    def test_drawn_table_is_shown_once(self) -> None:
        got = self.got
        self.assertIn("| 1 | 2 |", got["table_before_viz"], "the raw chunk is the fallback until the draw")
        self.assertEqual(got["table_drawn"]["text"], "HIST takeaway")
        self.assertIn("ab12", got["table_drawn"]["figure"], "the viz holds the rows")
        self.assertEqual(got["history_bubbles"][0], "HIST takeaway", "a saved turn follows the same rule")
        self.assertIn("| 1 | 2 |", got["history_bubbles"][1], "a failed saved-turn draw keeps the raw table")

    def test_failed_draw_shows_the_raw_table(self) -> None:
        self.assertIn("| 1 | 2 |", self.got["table_failed"]["text"])
        self.assertIn("Source: s", self.got["table_failed"]["text"])
        self.assertEqual(self.got["table_failed"]["figure"], "chart unavailable")

    def test_fenced_viz_text_is_unchanged(self) -> None:
        self.assertEqual(self.got["fenced"], "Fenced takeaway.")

    def test_script_like_labels_are_text_not_markup(self) -> None:
        self.assertEqual(self.got["script_elements"], 0)
        self.assertEqual(self.got["inner_html_writes"], 0)
        self.assertGreaterEqual(self.got["svg_elements"], 1)
        self.assertIn("<script>alert(1)</script>", self.got["uat_text"], "shown as literal text")


if __name__ == "__main__":
    unittest.main(verbosity=2)
