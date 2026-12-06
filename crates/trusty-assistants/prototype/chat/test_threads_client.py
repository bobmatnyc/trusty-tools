"""Page-side checks for thread names and projects (#12617).

Why: the header and the message box must show the open thread's name and
project, the name must come from its own event (never from reply text), a
tap on the project must re-select it, and a file picked from a document
folder must tell the server its root.
What: runs the page's own script under Node against a stand-in DOM (the
``test_docs_client.py`` approach); fetch answers from a test-only table and
records every request; EventSource is a stub whose listeners the test fires.
Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_threads_client`` from this directory.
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
function node(tag) {
  const t = { tagName: String(tag).toLowerCase(), children: [], attrs: {}, dataset: {}, style: {}, l: {},
    hidden: false, value: "", disabled: false, checked: false, className: "", _text: "", scrollHeight: 32, open: false };
  const p = new Proxy(t, { get(o, k) { if (k in o) return o[k]; if (typeof k === "symbol") return undefined; return () => node("x"); } });
  t.append = (...xs) => xs.forEach((x) => t.children.push(typeof x === "string" ? text(x) : x));
  t.replaceChildren = (...xs) => { t.children = []; t.append(...xs); };
  t.setAttribute = (k, v) => { t.attrs[k] = String(v); };
  t.addEventListener = (k, f) => { t.l[k] = f; };
  t.showModal = () => { t.open = true; };
  t.close = () => { t.open = false; };
  t.classList = { add(c) { t.className = (t.className + " " + c).trim(); },
    remove(c) { t.className = t.className.split(" ").filter((x) => x && x !== c).join(" "); },
    toggle(c, on) { if (on) t.classList.add(c); else t.classList.remove(c); } };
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
global.location = { hostname: "host.example.com", host: "host.example.com" };
const sources = [];
global.EventSource = function (url) { this.url = url; this.l = {}; this.addEventListener = (k, f) => { this.l[k] = f; }; this.close = () => {}; sources.push(this); };
const calls = [];
const THREAD = { id: "thr_" + "1".repeat(16), assistant: "uat", name: "plan the fixture", name_source: "first-message",
  project: "Unsorted", project_source: "unsorted", parent: null, updated: 2, created: 1, turn_count: 1 };
global.fetch = async (url, opts) => {
  calls.push({ url, method: (opts && opts.method) || "GET", headers: (opts && opts.headers) || {},
    body: opts && typeof opts.body === "string" ? JSON.parse(opts.body) : null });
  let body = { mode: "console", backend: "fixture", default: "uat", assistants: [{ id: "uat", name: "uat", instructions: "", answering: 0 }] };
  if (/chat\/history$/.test(url)) body = { backend: "fixture", turns: [] };
  if (url === "/api/docs/roots") body = { roots: [{ id: "0", name: "notes" }] };
  if (url.startsWith("/api/docs/list")) body = { root: "0", path: "", entries: [{ name: "a.md", dir: false, size: 5 }] };
  if (/chat\/attach/.test(url)) body = { id: "att1", name: "a.md", size: 1, root: "notes" };
  if (/chat\/turn$/.test(url)) body = { turn_id: "T" + calls.length, attachments: [], thread: THREAD };
  if (/\/projects$/.test(url)) body = { projects: ["notes", "Unsorted"] };
  if (/\/project$/.test(url)) body = { ...THREAD, name: "Fixture plan", project: "notes", project_source: "manual" };
  if (url.startsWith("/api/threads")) body = { threads: [], assistants: ["uat"] };
  return { ok: true, status: 200, json: async () => body, blob: async () => new Blob(["x"]) };
};
const tick = () => new Promise((r) => setTimeout(r, 30));
const fire = (es, k, d) => es.l[k]({ data: JSON.stringify(d) });
const out = {};
(async () => {
  new Function(code)();
  await tick();
  out.before = { title: byId["thread-title"].textContent, row_hidden: byId["project-row"].hidden };
  byId.text.value = "plan the fixture"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  out.sent = calls.find((c) => /chat\/turn$/.test(c.url)).body;
  out.first = { title: byId["thread-title"].textContent, project: byId["hdr-project"].textContent,
    chip: byId["project-btn"].textContent, row_hidden: byId["project-row"].hidden };
  const es = sources[sources.length - 1];
  fire(es, "chunk", { text: "Answer for the fixture." });
  fire(es, "thread", { id: THREAD.id, name: "Fixture plan", project: "Unsorted", project_source: "unsorted" });
  fire(es, "done", {});
  await tick();
  out.named = byId["thread-title"].textContent;
  out.events_text = byId.events.textContent;
  byId["project-btn"].onclick(); await tick();
  out.dialog_open = byId["project-dialog"].open;
  const items = byId["project-list"].children.map((li) => li.children[0]);
  out.items = items.map((b) => b.textContent + (b.attrs["aria-current"] ? "*" : ""));
  items[0].onclick(); await tick();
  const post = calls.find((c) => /\/project$/.test(c.url));
  out.post = { url: post.url, method: post.method, body: post.body };
  out.after = { project: byId["hdr-project"].textContent, chip: byId["project-btn"].textContent, dialog_open: byId["project-dialog"].open };
  byId.text.value = "again"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  out.second = calls.filter((c) => /chat\/turn$/.test(c.url))[1].body;
  fire(sources[sources.length - 1], "done", {}); await tick();
  // A file picked from a document folder names its root to the server.
  byId["docs-btn"].onclick(); await tick();
  const cb = byId["docs-list"].children[0].children[0]; cb.checked = true; cb.onchange();
  byId["docs-attach"].onclick(); await tick(); await tick();
  const att = calls.find((c) => /chat\/attach/.test(c.url));
  out.attach_header = att && att.headers["X-Doc-Root"];
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ThreadClientTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(HARNESS, encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60)
        if run.returncode != 0:
            raise AssertionError(run.stderr)
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_no_thread_shows_no_project(self) -> None:
        # #12453: an assistant with no thread opens an untitled one; it has no project until its first message.
        self.assertEqual(self.got["before"], {"title": "Untitled thread", "row_hidden": True})

    def test_the_header_and_message_box_show_the_thread_project(self) -> None:
        self.assertEqual(self.got["first"], {"title": "plan the fixture", "project": "Unsorted",
                                             "chip": "Unsorted", "row_hidden": False})

    def test_the_name_comes_from_its_event_never_from_reply_text(self) -> None:
        self.assertEqual(self.got["named"], "Fixture plan")
        self.assertNotIn("Fixture plan", self.got["events_text"])

    def test_tapping_the_project_re_selects_it(self) -> None:
        self.assertTrue(self.got["dialog_open"])
        self.assertEqual(self.got["items"], ["notes", "Unsorted*"])
        self.assertEqual(self.got["post"], {"url": "/api/assistants/uat/threads/thr_" + "1" * 16 + "/project",
                                            "method": "POST", "body": {"project": "notes"}})
        self.assertEqual(self.got["after"], {"project": "notes", "chip": "notes", "dialog_open": False})

    def test_turns_go_to_the_open_thread(self) -> None:
        self.assertNotIn("thread_id", self.got["sent"])
        self.assertEqual(self.got["second"]["thread_id"], "thr_" + "1" * 16)

    def test_a_picked_file_names_its_root(self) -> None:
        self.assertEqual(self.got["attach_header"], "0")


if __name__ == "__main__":
    unittest.main(verbosity=2)
