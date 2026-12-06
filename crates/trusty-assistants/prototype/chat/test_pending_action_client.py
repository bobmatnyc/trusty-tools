"""The page shows a Pending action block as preformatted text (#12453).

Why: the owner approves on the strength of the block, so the page must show
every character from the ``Pending action `` header to the end of the reply as
stored. Markdown rendering or a ``ta-request`` form swap would change what the
owner reads (``pending_action.py`` keeps the server side as stored).
What: runs the page's own script under Node against a stand-in DOM (the
``test_reply_render.py`` approach). Saved turns carry the real block shape
(four-backtick fence, table row, ``Source`` and ``thread-name:`` lines, a
``viz`` span, a ``ta-request`` fence in the display text) and the page must
draw one ``pre`` holding the block byte for byte. A live turn and a saved turn
with a table viz redraw the reply from the viz ``text`` takeaway with the block
appended; both must follow the rule. Fixtures are synthetic.
Limits: the stand-in DOM does no layout; wrapping, scroll and dark mode need a
browser. Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_pending_action_client`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

PAGE = Path(__file__).resolve().parent / "static" / "index.html"

HEADER = "Pending action wa-0000000001 (reply yes to approve):"
VIZ_SPAN = '```viz\n{"kind": "bar", "title": "Hours", "labels": ["Tue", "Wed"], "values": [2, 3]}\n```'
TA_FENCE = '```ta-request\n{"id": "pick-slot", "question": "Which?", "fields": []}\n```'
BODY = "\n".join(["| item | count |", "|---|---:|", "| alpha | 3 |", "Source: example.com calendar",
                  "thread-name: Fixture approval", VIZ_SPAN, TA_FENCE])
BLOCK = f"{HEADER}\n````\n{BODY}\n````"
REQUEST = {"id": "pick-slot", "question": "Which slot?", "status": "open",
           "fields": [{"name": "note", "label": "Note", "kind": "text", "required": False}]}
TABLE_VIZ = {"kind": "table", "title": "", "columns": ["item", "count"], "rows": [["alpha", "3"]], "source": "example.com"}
RAW_TABLE = "Takeaway line.\n\n| item | count |\n|---|---:|\n| alpha | 3 |\n\nSource: example.com"

HARNESS = r"""
const fs = require("fs");
const html = fs.readFileSync(process.argv[2], "utf8");
const CASES = JSON.parse(process.argv[3]);
const code = html.slice(html.lastIndexOf("<script>") + 8, html.lastIndexOf("</script>"));
function node(tag) {
  const t = { tagName: String(tag).toLowerCase(), children: [], attrs: {}, dataset: {}, style: {},
    hidden: false, value: "", disabled: false, className: "", _text: "" };
  const p = new Proxy(t, {
    get(o, k) { if (k in o) return o[k]; if (typeof k === "symbol") return undefined; return () => node("x"); },
    set(o, k, v) { o[k] = v; return true; },
  });
  t.append = (...xs) => xs.forEach((x) => t.children.push(typeof x === "string" ? text(x) : x));
  t.replaceChildren = (...xs) => { t.children = []; t.append(...xs); };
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
  turns: CASES.map((c, i) => Object.assign({ turn_id: "h" + i, at: "09:00", text: "q", attachments: [], reply: c.reply, state: "done" },
    c.viz ? { viz: c.viz } : {}, c.request ? { request: c.request } : {})) };
global.fetch = async (url) => {
  let body = { mode: "console", backend: "console", default: "uat", assistants: [{ id: "uat", name: "Uat", instructions: "", answering: 0 }] };
  if (/\/api\/threads/.test(url)) body = { threads: [SAVED] };
  if (url === "/api/assistants/uat/threads/" + SAVED.id) body = SAVED;
  if (/chat\/turn$/.test(url)) body = { turn_id: "T1", attachments: [], thread: { id: "thr_1", name: "n", project: "p" } };
  return { ok: true, status: 200, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 20));
const walk = (n, f) => { f(n); (n.children || []).forEach((c) => walk(c, f)); };
const replies = () => { const out = []; walk(byId.events, (n) => { if (/\bassistant\b/.test(n.className)) out.push(n); }); return out; };
const bubbleOf = (ev) => ev.children.find((c) => c.className === "bubble");
// What a bubble holds: every pre, the forms and strong runs, any element a text could have made, the paragraph texts.
const describe = (b) => {
  const o = { pres: [], forms: 0, strong: [], tags: [], paras: [], links: 0 };
  walk(b, (n) => {
    if (n.tagName === "pre") o.pres.push(n.textContent);
    if (n.tagName === "form") o.forms++;
    if (n.tagName === "strong") o.strong.push(n.textContent);
    if (n.tagName === "a") o.links++;
    if (n.tagName === "p") o.paras.push(n.textContent);
    if (n.tagName !== "#text") o.tags.push(n.tagName);
  });
  return o;
};
const out = { history: [] };
(async () => {
  new Function(code)();
  await tick();
  replies().forEach((r) => out.history.push(describe(bubbleOf(r))));
  const n0 = replies().length;
  // A live turn: the raw answer streams in, the viz takeaway replaces it, the stream ends and the reply is drawn.
  byId.text.value = "go"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const es = sources[sources.length - 1];
  es.l.chunk({ data: JSON.stringify({ text: process.argv[4] }) });
  out.live_streaming = describe(bubbleOf(replies()[n0]));
  es.l.viz({ data: JSON.stringify(JSON.parse(process.argv[5])) });
  es.l.done({ data: "{}" }); await tick(); await tick();
  out.live = describe(bubbleOf(replies()[n0]));
  console.log(JSON.stringify(out));
})();
"""


def run(cases: list[dict], live_raw: str = "", live_viz: dict | None = None) -> dict:
    """Run the page under the stand-in DOM: ``cases`` as saved turns, then one live turn."""
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(HARNESS, encoding="utf-8")
        argv = ["node", str(script), str(PAGE), json.dumps(cases), live_raw, json.dumps(live_viz or {})]
        done = subprocess.run(argv, capture_output=True, text=True, timeout=30, check=False)
    assert done.returncode == 0, done.stderr
    return json.loads(done.stdout.strip().splitlines()[-1])


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class PendingBlockPageTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.cases = {
            "real": {"reply": "Please approve.\n\n" + BLOCK},
            "marks": {"reply": f"{HEADER}\n```\n**bold** and\n# heading\nsee [x](https://example.com/a) and https://example.com/b\n```"},
            "html": {"reply": f"{HEADER}\n```\n<img src=x onerror=alert(1)> <script>alert(2)</script>\n```"},
            "before": {"reply": "Before **bold** text.\n\n" + TA_FENCE + "\n" + BLOCK, "request": REQUEST},
            "plain": {"reply": "Plain **bold** answer.\n\n" + TA_FENCE + "\n", "request": REQUEST},
            "mid_line": {"reply": "Note **bold**: see Pending action 12 (x) here.\n\npending action 7 (lower)\nPending action\nend"},
            "viz": {"reply": RAW_TABLE + "\n\n" + BLOCK, "viz": dict(TABLE_VIZ, text="Takeaway line.\n\n" + BLOCK)},
        }
        names = list(cls.cases)
        live_text = "Takeaway line.\n\n" + BLOCK
        got = run([cls.cases[n] for n in names], RAW_TABLE + "\n\n" + BLOCK, dict(TABLE_VIZ, text=live_text))
        cls.got = dict(zip(names, got["history"]))
        cls.live = got["live"]

    def test_6a_the_real_shape_is_one_pre_equal_to_the_stored_block_and_no_form(self) -> None:
        got = self.got["real"]
        self.assertEqual([p for p in got["pres"] if p == BLOCK], [BLOCK])
        self.assertEqual(got["pres"].count(BLOCK), 1)
        self.assertEqual(got["forms"], 0)

    def test_6a_a_ta_request_fence_ending_the_display_is_not_swapped_for_the_stored_form(self) -> None:
        reply = "Please approve.\n\n" + f"{HEADER}\n```\nrow\n{TA_FENCE}"
        got = run([{"reply": reply, "request": REQUEST}])["history"][0]
        self.assertEqual(got["pres"].count(reply[len("Please approve.\n\n"):]), 1)
        self.assertEqual(got["forms"], 1, "only the stored request's own form, never in place of the block's fence")

    def test_6b_markdown_marks_stay_literal(self) -> None:
        got = self.got["marks"]
        self.assertEqual(got["pres"], [f"{HEADER}\n```\n**bold** and\n# heading\nsee [x](https://example.com/a) and https://example.com/b\n```"])
        self.assertEqual((got["strong"], got["links"]), ([], 0))

    def test_6c_html_looking_text_makes_no_element(self) -> None:
        got = self.got["html"]
        self.assertEqual(got["pres"], [f"{HEADER}\n```\n<img src=x onerror=alert(1)> <script>alert(2)</script>\n```"])
        self.assertFalse({"img", "script"} & set(got["tags"]))

    def test_6d_guard_text_before_the_header_is_still_markdown_and_its_fence_still_a_form(self) -> None:
        got = self.got["before"]
        self.assertEqual(got["strong"], ["bold"])
        self.assertEqual(got["forms"], 1)

    def test_6e_guard_a_reply_without_the_header_renders_as_before(self) -> None:
        got = self.got["plain"]
        self.assertEqual((got["strong"], got["forms"]), (["bold"], 1))
        self.assertEqual(got["pres"], [])

    def test_6e_guard_mid_line_lower_case_and_unspaced_text_is_not_a_header(self) -> None:
        got = self.got["mid_line"]
        self.assertEqual(got["strong"], ["bold"])
        self.assertEqual(got["pres"], [])
        self.assertIn("Pending action 12", "".join(got["paras"]))

    def test_6f_a_saved_viz_takeaway_redraw_keeps_the_block_as_text(self) -> None:
        got = self.got["viz"]
        self.assertEqual(got["pres"].count(BLOCK), 1)
        self.assertEqual(got["forms"], 0)

    def test_6f_a_live_viz_takeaway_redraw_keeps_the_block_as_text(self) -> None:
        self.assertEqual(self.live["pres"].count(BLOCK), 1)
        self.assertEqual(self.live["forms"], 0)


if __name__ == "__main__":
    unittest.main()
