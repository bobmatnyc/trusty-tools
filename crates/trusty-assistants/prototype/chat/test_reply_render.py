"""Page-side checks for the reply renderer and the action row under each answer.

Why: issue 12453 renders an assistant answer as paragraphs with **bold** and
bare http(s) links, and puts copy, branch and clip under it. The renderer must
build DOM only, so text that looks like markup stays text.
What: runs the page's own script under Node against a stand-in DOM (the
``test_viz_client.py`` approach) that counts ``innerHTML`` writes. A saved
thread turn and a live streamed turn carry bold runs, blank-line paragraphs, a URL
and script-like text; the test reads back the built nodes, clicks the copy
icon against a stubbed clipboard, and checks the action order. A static check
reads the script for any HTML-string API. Three failed asks follow: a 503 on
send, a stream that closes early and a ``failure`` event; each must leave its
error text in the transcript, under the owner's message (#12453).
Limits: the stand-in DOM does no layout; ``test_layout.py`` measures the page
in Chrome. Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_reply_render`` from this directory.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import urllib.parse
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import doc_roots  # noqa: E402

PAGE = Path(__file__).resolve().parent / "static" / "index.html"
ANSWER = ("Intro with **a bold run** here.\n\nSee https://example.com/a?b=1. Then stop. "
          "Open /docs?file=/d/a%20b.md now, not x/docs?file=y.\n \n"
          "<script>alert(1)</script> and <b>not bold</b> and **https://example.org/x**")

HARNESS = r"""
const fs = require("fs");
const html = fs.readFileSync(process.argv[2], "utf8");
const ANSWER = process.argv[3];
const code = html.slice(html.lastIndexOf("<script>") + 8, html.lastIndexOf("</script>"));
let innerHTMLWrites = 0;
function node(tag) {
  const t = { tagName: String(tag).toLowerCase(), children: [], attrs: {}, dataset: {}, style: {},
    hidden: false, value: "", disabled: false, className: "", _text: "" };
  const p = new Proxy(t, {
    get(o, k) { if (k in o) return o[k]; if (typeof k === "symbol") return undefined; return () => node("x"); },
    set(o, k, v) { if (k === "innerHTML" || k === "outerHTML") innerHTMLWrites++; o[k] = v; return true; },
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
const copied = [];
let clipFail = false; // #12453 Part G: set to make both clipboard paths fail
Object.defineProperty(globalThis, "navigator", { value: { clipboard: { writeText: async (s) => {
  if (clipFail) throw new Error("denied"); copied.push(s); } } }, configurable: true });
document.body = node("body"); document.execCommand = () => !clipFail;
global.isSecureContext = true;
const sources = [];
global.EventSource = function (url) { this.l = {}; sources.push(this); };
EventSource.prototype.addEventListener = function (k, f) { this.l[k] = f; };
EventSource.prototype.close = function () {};
let turnFail = null; // #12453: set to answer chat/turn with an HTTP error
global.fetch = async (url) => {
  if (turnFail && /chat\/turn$/.test(url)) return { ok: false, status: turnFail.status, json: async () => ({ error: turnFail.error }) };
  let body = { mode: "console", backend: "console", default: "uat", assistants: [{ id: "uat", name: "Uat", instructions: "", answering: 0 }] };
  // #12453: uat's last used thread holds one saved answer; the page opens it on load.
  const saved = { id: "thr_" + "1".repeat(16), assistant: "uat", name: "Saved", name_source: "model", project: "p", updated: 1,
    turns: [{ turn_id: "h1", at: "09:00", text: "q", attachments: [], reply: ANSWER, state: "done" }] };
  if (/\/api\/threads/.test(url)) body = { threads: [saved] };
  if (url === "/api/assistants/uat/threads/" + saved.id) body = saved;
  if (/chat\/turn$/.test(url)) body = { turn_id: "T1", attachments: [], thread: { id: "thr_1", name: "n", project: "p" } };
  // #13125: a lost stream re-reads its thread; the turn was saved failed.
  if (url === "/api/assistants/uat/threads/thr_1") body = { id: "thr_1", assistant: "uat", name: "n", project: "p", updated: 2,
    turns: [{ turn_id: "T1", text: "qdrop", attachments: [], state: "failed", error: "assistant stopped" }] };
  return { ok: true, status: 200, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 20));
const walk = (n, f) => { f(n); (n.children || []).forEach((c) => walk(c, f)); };
const shape = (n) => n.tagName === "#text" ? n.textContent
  : { tag: n.tagName, cls: n.className, href: n.href, target: n.target, rel: n.rel, svg: n.children.some((c) => c.tagName === "svg"),
      kids: n.children.filter((c) => c.tagName !== "svg").map(shape) };
const replies = () => { const out = []; walk(byId.events, (n) => { if (/\bassistant\b/.test(n.className)) out.push(n); }); return out; };
const bubbleOf = (ev) => ev.children.find((c) => c.className === "bubble");
const actionsOf = (ev) => ev.children.find((c) => c.className === "actions");
const out = {};
(async () => {
  // #12453 Part G: expose replyBlock from the page's closure for the DOM-body check.
  new Function(code.replace(/\}\)\(\);\s*$/, "globalThis.__replyBlock = typeof replyBlock === \"function\" ? replyBlock : null;\n})();\n"))();
  await tick();
  const hist = replies()[0];
  out.history = bubbleOf(hist).children.map(shape);
  out.history_actions = actionsOf(hist).children.map((c) => c.attrs["aria-label"] || c.className + ":" + c.textContent);
  await actionsOf(hist).children[0].onclick(); await tick();
  out.copied = copied.slice();
  // #12453 Part G: each reply block's label, buttons and body; then wrap twice, then copy after the body is changed.
  const found = []; walk(bubbleOf(hist), (n) => { if (/\brblock\b/.test(n.className)) found.push(n); });
  out.hrefs = []; walk(bubbleOf(hist), (n) => { if (n.tagName === "a") out.hrefs.push(n.href); });
  out.blocks = [];
  for (const b of found) {
    const [head, body] = b.children, btns = head.children.slice(1);
    const rec = { cls: b.className, label: head.children[0].textContent, buttons: btns.map((x) => x.textContent),
      body_tag: body.tagName, body_text: body.textContent, links: [], wrap: [b.dataset.wrap] };
    walk(body, (n) => { if (n.tagName === "a") rec.links.push(n.href); });
    const wrapBtn = btns.find((x) => /\brb-wrap\b/.test(x.className)), copyBtn = btns.find((x) => /\brb-copy\b/.test(x.className));
    if (wrapBtn) { await wrapBtn.onclick(); rec.wrap.push(b.dataset.wrap); await wrapBtn.onclick(); rec.wrap.push(b.dataset.wrap); }
    body.textContent = "changed in the DOM";
    const before = copied.length; if (copyBtn) { await copyBtn.onclick(); await tick(); } rec.copied = copied.slice(before);
    out.blocks.push(rec);
  }
  // #12453 Part G: a copy whose clipboard write and fallback both fail must not report success.
  const failBtn = found.length ? found[0].children[0].children.find((x) => /\brb-copy\b/.test(x.className)) : null;
  if (failBtn) { clipFail = true; const before = copied.length; await failBtn.onclick(); clipFail = false;
    out.failed_copy = { label: failBtn.textContent, copied: copied.length - before }; }
  // #12453 Part G: the same component takes a DOM body (Part F puts a form in it).
  if (typeof globalThis.__replyBlock === "function") {
    const form = node("form"); form.append(node("input"));
    const blk = globalThis.__replyBlock("form", "request", form, {});
    out.form_block = { cls: blk.className, head: blk.children[0].children.map((c) => c.className),
      body: blk.children[1].className, holds_form: blk.children[1].children[0] === form };
  }
  // A live turn: raw while streaming, rendered once the stream ends.
  byId.text.value = "go"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const es = sources[sources.length - 1];
  es.l.chunk({ data: JSON.stringify({ text: "One **two**.\n\nThree" }) });
  const live = replies()[replies().length - 1];
  // #12453: the raw text sits in the capped .stream element until the turn ends.
  out.live_streaming = bubbleOf(live).children.map((c) => [c.tagName, c.className, (c.children || []).map((k) => k.tagName)]);
  es.l.done({ data: "{}" }); await tick();
  out.live = bubbleOf(live).children.map(shape);
  out.live_actions = actionsOf(live).children.map((c) => c.attrs["aria-label"] || c.className);
  // #12453: failed asks. Each owner message is followed by a transcript line that holds the error.
  const thread = () => byId.events.children[byId.events.children.length - 1];
  // #13112: an owner message is matched by its bubble; its time sits under the bubble.
  const said = (n) => (n.children.find((c) => c.className === "bubble") || n).textContent;
  const after = (q) => { const k = thread().children; const i = k.findIndex((n) => /\bowner\b/.test(n.className) && said(n) === q);
    return k.slice(i + 1).filter((n) => !n.hidden).map((n) => ({ cls: n.className, text: n.textContent, own_text: n._text, role: n.attrs.role })); };
  const ask = async (q) => { byId.text.value = q; byId.compose.onsubmit({ preventDefault() {} }); await tick(); };
  turnFail = { status: 503, error: "assistant not running" };
  await ask("q503"); out.fail_send = after("q503");
  turnFail = null;
  await ask("qdrop"); sources[sources.length - 1].onerror(); await tick(); out.fail_stream = after("qdrop");
  await ask("qfail"); const fs2 = sources[sources.length - 1];
  fs2.l.failure({ data: JSON.stringify({ error: "protocol mismatch" }) }); fs2.l.done({ data: "{}" }); await tick();
  out.fail_event = after("qfail");
  let scripts = 0; walk(byId.events, (n) => { if (n.tagName === "script" || n.tagName === "b") scripts++; });
  out.markup_elements = scripts;
  out.inner_html_writes = innerHTMLWrites;
  console.log(JSON.stringify(out));
})();
"""


def render(answer: str) -> dict:
    """Run the page's script under the stand-in DOM with ``answer`` as the saved reply."""
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(HARNESS, encoding="utf-8")
        run = subprocess.run(["node", str(script), str(PAGE), answer], capture_output=True, text=True, timeout=30, check=False)
    assert run.returncode == 0, run.stderr
    return json.loads(run.stdout.strip().splitlines()[-1])


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ReplyRenderTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.got = render(ANSWER)

    def test_blank_lines_split_paragraphs(self) -> None:
        self.assertEqual([p["tag"] for p in self.got["history"]], ["p", "p", "p"])

    def test_double_asterisks_become_bold(self) -> None:
        first = self.got["history"][0]["kids"]
        self.assertEqual(first[0], "Intro with ")
        self.assertEqual((first[1]["tag"], first[1]["kids"]), ("strong", ["a bold run"]))
        self.assertEqual(first[2], " here.")

    def test_a_bare_url_is_a_new_tab_link_with_a_globe_and_its_punctuation_stays_text(self) -> None:
        kids = self.got["history"][1]["kids"]
        self.assertEqual(kids[0], "See ")
        link = kids[1]
        self.assertEqual((link["tag"], link["cls"], link["href"], link["kids"]), ("a", "ref", "https://example.com/a?b=1", ["https://example.com/a?b=1"]))
        self.assertEqual((link["target"], link["rel"]), ("_blank", "noopener noreferrer"))
        self.assertTrue(link["svg"], "no globe icon")
        self.assertEqual(kids[2], ". Then stop. Open ")
        # #12832: a same-origin editor link at a word start is a link too; one inside a word is text.
        editor = kids[3]
        self.assertEqual((editor["tag"], editor["href"], editor["kids"]), ("a", "/docs?file=/d/a%20b.md", ["/docs?file=/d/a%20b.md"]))
        self.assertEqual(kids[4], " now, not x/docs?file=y.")
        bold_link = self.got["history"][2]["kids"][-1]
        self.assertEqual((bold_link["tag"], bold_link["kids"][0]["href"]), ("strong", "https://example.org/x"))

    def test_script_like_text_stays_text(self) -> None:
        third = self.got["history"][2]["kids"]
        self.assertEqual(third[0], "<script>alert(1)</script> and <b>not bold</b> and ")
        self.assertEqual(self.got["markup_elements"], 0)
        self.assertEqual(self.got["inner_html_writes"], 0)

    def test_the_script_uses_no_html_string_api(self) -> None:
        page = PAGE.read_text(encoding="utf-8")
        code = page[page.rindex("<script>"):page.rindex("</script>")]
        self.assertIsNone(re.search(r"\.(innerHTML|outerHTML|insertAdjacentHTML)\b", code))
        self.assertIn("function renderReply(", code)

    def test_copy_branch_clip_then_time_under_the_answer_and_copy_takes_the_raw_text(self) -> None:
        self.assertEqual(self.got["history_actions"], ["Copy reply", "Branch from here", "Clip selection", "act-time:09:00"])
        self.assertEqual(self.got["copied"], [ANSWER])
        self.assertEqual(self.got["live_actions"], ["Copy reply", "Branch from here", "Clip selection", "act-time"])

    def test_a_live_reply_is_raw_while_streaming_and_rendered_when_done(self) -> None:
        self.assertEqual(self.got["live_streaming"], [["div", "stream", ["#text"]]])
        self.assertEqual([p["tag"] for p in self.got["live"]], ["p", "p"])
        self.assertEqual(self.got["live"][0]["kids"][1]["tag"], "strong")


    # #12453: a failed ask shows where the user is looking, not only in the More popover.
    def test_an_http_error_on_send_is_a_transcript_line_under_the_owner_message(self) -> None:
        self.assertEqual(self.got["fail_send"], [{"cls": "ev fail", "text": "send failed: 503 assistant not running",
                                                  "own_text": "send failed: 503 assistant not running", "role": "alert"}])

    def test_a_stream_that_closes_early_shows_the_saved_turn_under_the_owner_message(self) -> None:
        # #13125: the page reads the saved turn rather than calling the turn failed; this one was saved failed.
        self.assertIn("failed: assistant stopped", " ".join(e["text"] for e in self.got["fail_stream"]))
        self.assertEqual([e for e in self.got["fail_stream"] if e["cls"] == "ev fail"], [])

    def test_a_failure_event_shows_its_error_text_in_the_turn(self) -> None:
        self.assertIn("failed: protocol mismatch", " ".join(e["text"] for e in self.got["fail_event"]))
        self.assertEqual(self.got["inner_html_writes"], 0)

    def test_the_failure_line_and_inline_links_use_design_tokens(self) -> None:
        page = PAGE.read_text(encoding="utf-8")
        fail = re.search(r"\.ev\.fail \{([^}]*)\}", page).group(1)
        self.assertIn("color: var(--trusty-danger)", fail)
        self.assertNotRegex(fail, r"mono|display|#[0-9a-fA-F]{3}")
        link = re.search(r"\.bubble a\.ref \{([^}]*)\}", page).group(1)
        self.assertIn("color: var(--trusty-info)", link)


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class MarkdownDocsLinkTests(unittest.TestCase):
    """#12832: a model reply writes the editor link as ``[URL](URL)``; it must open the file."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        doc = Path(cls.tmp.name) / "draft one.md"
        doc.write_text("# Draft\n", encoding="utf-8")
        cls.url = "/docs?file=" + urllib.parse.quote(str(doc))
        cls.roots = doc_roots.DocRoots([cls.tmp.name])
        cls.got = render(f"Saved to [{cls.url}]({cls.url}).\n\nOpen [draft]({cls.url}) or {cls.url} here.")

    def test_a_markdown_link_whose_text_is_its_url_is_one_link_that_locates_the_file(self) -> None:
        kids = self.got["history"][0]["kids"]
        links = [k for k in kids if isinstance(k, dict)]
        self.assertEqual([(a["tag"], a["href"], a["kids"]) for a in links], [("a", self.url, [self.url])])
        self.assertEqual(kids, ["Saved to ", links[0], "."])
        # The docs page passes the href's `file` to /api/docs/locate; it must name the real file.
        file = urllib.parse.parse_qs(urllib.parse.urlsplit(kids[1]["href"]).query)["file"][0]
        self.assertEqual(self.roots.locate(file), ("0", "draft one.md"))

    def test_a_markdown_link_with_other_text_and_a_bare_link_render_as_before(self) -> None:
        kids = self.got["history"][1]["kids"]
        self.assertEqual(kids[0], "Open [draft](")
        self.assertEqual((kids[1]["href"], kids[1]["kids"]), (self.url, [self.url]))
        self.assertEqual(kids[2], ") or ")
        self.assertEqual((kids[3]["href"], kids[3]["kids"]), (self.url, [self.url]))
        self.assertEqual(kids[4:], [" here."])


PARA_SPLIT = re.compile(r"\n[ \t]*\n")
FENCE_BODY = "  lead\ttab café → 日本 <script>alert(1)</script>  \n\n<b>x</b> javascript:alert(1)\t"
BLOCKS = ("Run this:\n\n```bash\n" + FENCE_BODY + "\n```\n\n```\nplain = 1\n```\n\n```Evil<script>\nx\n```\n\n"
          "```" + "a" * 21 + "\ny\n```\n\n/srv/example/app.log\n\n$ tail -n 20 /srv/example/app.log\n\n"
          "https://example.com/status\n\njavascript:alert(1)\n\ndata:text/html,<b>x</b>\n\nDone.")


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ReplyBlockTests(unittest.TestCase):
    """#12453 Part G: fences, a lone path, command or URL render as one block kind with label, wrap and copy."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.got = render(BLOCKS)
        cls.blocks = cls.got["blocks"]

    def test_a_fence_renders_one_block_with_label_wrap_copy_and_verbatim_body(self) -> None:
        kids = self.got["history"]
        self.assertEqual(kids[0]["tag"], "p")
        self.assertRegex(kids[1]["cls"], r"\brblock\b")
        code = self.blocks[0]
        self.assertRegex(code["cls"], r"\brb-code\b")
        self.assertEqual((code["label"], code["buttons"], code["body_tag"]), ("bash", ["wrap", "copy"], "pre"))
        self.assertEqual(code["body_text"], FENCE_BODY)
        self.assertEqual((self.blocks[1]["label"], self.blocks[1]["body_text"]), ("code", "plain = 1"))

    def test_a_lone_path_command_and_url_render_as_blocks(self) -> None:
        got = [(b["cls"].split()[1], b["label"], b["body_text"]) for b in self.blocks[4:]]
        self.assertEqual(got, [("rb-text", "path", "/srv/example/app.log"),
                               ("rb-text", "command", "$ tail -n 20 /srv/example/app.log"),
                               ("rb-url", "link", "https://example.com/status")])
        self.assertEqual(self.blocks[6]["links"], ["https://example.com/status"])
        self.assertEqual([k["tag"] for k in self.got["history"][8:]], ["p", "p", "p"])

    def test_copy_puts_the_exact_original_string_on_the_clipboard(self) -> None:
        # The harness changes each body's text before the click, so a copy read from the DOM fails here.
        self.assertEqual([b["copied"] for b in self.blocks],
                         [[FENCE_BODY], ["plain = 1"], ["x"], ["y"], ["/srv/example/app.log"],
                          ["$ tail -n 20 /srv/example/app.log"], ["https://example.com/status"]])

    def test_the_wrap_toggle_flips_between_no_wrap_and_wrap(self) -> None:
        self.assertEqual(self.blocks[0]["wrap"], ["0", "1", "0"])
        self.assertEqual(self.blocks[4]["wrap"], ["1", "0", "1"])
        page = PAGE.read_text(encoding="utf-8")
        self.assertIn("white-space: pre;", re.search(r"\.rb-body \{([^}]*)\}", page).group(1))
        self.assertIn("white-space: pre-wrap", re.search(r'\.rblock\[data-wrap="1"\] \.rb-body \{([^}]*)\}', page).group(1))

    def test_one_component_builds_every_block_and_hosts_a_dom_body(self) -> None:
        page = PAGE.read_text(encoding="utf-8")
        code = page[page.rindex("<script>"):page.rindex("</script>")]
        self.assertEqual(code.count('"rblock '), 1)
        self.assertEqual(self.got["form_block"], {"cls": "rblock rb-form", "head": ["rb-label", "rb-wrap"],
                                                  "body": "rb-body", "holds_form": True})

    def test_fence_markup_stays_text_and_a_bad_label_falls_back(self) -> None:
        self.assertEqual([b["label"] for b in self.blocks[:4]], ["bash", "code", "code", "code"])
        self.assertEqual((self.blocks[0]["links"], self.got["markup_elements"], self.got["inner_html_writes"]), ([], 0, 0))

    def test_javascript_and_data_urls_never_become_links(self) -> None:
        self.assertEqual(self.got["hrefs"], ["https://example.com/status"])
        self.assertEqual([k["kids"] for k in self.got["history"][8:10]], [["javascript:alert(1)"], ["data:text/html,<b>x</b>"]])

    def assert_plain(self, answer: str) -> None:
        got = render(answer)
        self.assertEqual(got["blocks"], [])
        self.assertEqual([(p["tag"], "".join(k for k in p["kids"] if isinstance(k, str))) for p in got["history"]],
                         [("p", x) for x in PARA_SPLIT.split(answer) if x.strip()])

    def test_an_unclosed_or_malformed_fence_renders_as_plain_paragraphs(self) -> None:
        self.assert_plain("Intro\n\n```py\nprint(1)\n\n  tail")
        self.assert_plain("```py``` x\n\nnext ```")

    def test_a_reply_without_blocks_renders_as_before(self) -> None:
        self.assert_plain("git is a tool.\n\nLogs sit in /srv/example/app.log today.\n\n/srv/example is it?\n\nls")

    def test_a_url_line_inside_a_paragraph_is_a_url_block_between_its_neighbours(self) -> None:
        got = render("Read more here:\nhttps://example.com/status\nThen restart **it** now.")
        kids = got["history"]
        self.assertEqual([k["tag"] for k in kids], ["p", "div", "p"])
        self.assertEqual(kids[0]["kids"], ["Read more here:"])
        last = kids[2]["kids"]
        self.assertEqual((last[0], last[1]["tag"], last[1]["kids"], last[2]), ("Then restart ", "strong", ["it"], " now."))
        self.assertEqual([(b["label"], b["links"], b["copied"]) for b in got["blocks"]],
                         [("link", ["https://example.com/status"], ["https://example.com/status"])])
        self.assertEqual([k["tag"] for k in render("Read more here:\nhttps://example.com/status")["history"]], ["p", "div"])

    def test_prose_that_starts_with_a_tool_name_stays_a_paragraph(self) -> None:
        self.assert_plain("git history shows three authors on this file\n\ncurl is not installed on that host\n\n"
                          "$ 5 million was the budget")

    def test_real_commands_still_render_as_command_blocks(self) -> None:
        cmds = ["git status", "cargo test -p trusty-assistants --no-fail-fast", "$ ls -la", "./run.sh",
                "curl -fsS https://example.com/health"]
        got = render("\n\n".join(cmds))
        self.assertEqual([(b["label"], b["body_text"], b["copied"]) for b in got["blocks"]],
                         [("command", c, [c]) for c in cmds])

    def test_a_lone_dash_after_a_tool_name_is_prose_and_a_real_flag_is_a_command(self) -> None:
        self.assert_plain("git - the stupid content tracker\n\ncurl - a tool for transferring data")
        cmds = ["git -C /srv/example status", "curl -fsS https://example.com/health", "ls -la"]
        self.assertEqual([(b["label"], b["body_text"]) for b in render("\n\n".join(cmds))["blocks"]],
                         [("command", c) for c in cmds])

    def test_a_crlf_fence_copies_without_a_trailing_carriage_return(self) -> None:
        crlf = render("```bash\r\nls -la\r\necho hi\r\n```")["blocks"]
        lf = render("```bash\nls -la\necho hi\n```")["blocks"]
        self.assertEqual([b["copied"] for b in crlf], [["ls -la\r\necho hi"]])
        self.assertEqual([b["copied"] for b in lf], [["ls -la\necho hi"]])

    # See #13175: the card stands for a ```schedule block, so the reply never draws it, closed or unclosed.
    def test_a_schedule_fence_is_never_drawn_as_a_code_block(self) -> None:
        body = '{"instruction": "Check the build", "rule": {"kind": "hourly"}}'
        for answer in (f"Sure.\n\n```schedule\n{body}\n```\n", f"Sure.\n\n```schedule\n{body}\n\nmore"):
            got = render(answer)
            self.assertEqual((got["blocks"], [(k["tag"], k["kids"]) for k in got["history"]], got["copied"]),
                             ([], [("p", ["Sure."])], ["Sure."]), answer)

    # See #13175: the fence goes first, then the name line (#13196), so the name line still hides after a block.
    def test_a_name_line_after_a_schedule_fence_still_hides(self) -> None:
        got = render('Sure.\n\n```schedule\n{"instruction": "x"}\n```\n\nthread-name: Morning mail')
        self.assertEqual(([k["kids"] for k in got["history"]], got["blocks"], got["copied"]), ([["Sure."]], [], ["Sure."]))

    def test_a_failed_clipboard_write_does_not_report_success(self) -> None:
        self.assertEqual(self.got["failed_copy"], {"label": "copy failed", "copied": 0})


if __name__ == "__main__":
    unittest.main(verbosity=2)
