"""Codex-style transcript: the work fold, produced files, attachment thumbnails (#12615).

Why: a turn's work must fold into one "Worked for <duration>" line with its
steps in order, the result must lead with the files the turn produced, each
with a preview, and the owner's message must show its attachments.
What: ``WorkRecordTests`` and ``ProducedFileTests`` drive the mock stream of
an in-process server over a temp run dir and read the thread record and the
file routes; ``TranscriptClientTests`` runs the page script under Node (the
``test_threads_client.py`` stand-in DOM) for the fold, the file links, the
owner bubble's thumbnails and the header.
Run: ``python3 -m unittest -v test_transcript`` from this directory.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import unittest
import urllib.request
from pathlib import Path

import mock_stream
from test_threads import ChatCase
from test_composer_client import PHOTO_STUB
from test_threads_client import HARNESS as BASE_HARNESS
from test_threads_client import PAGE


class WorkRecordTests(ChatCase):
    def test_the_turn_records_its_steps_in_order_and_the_result_after_them(self) -> None:
        d = self.turn("mock-a", "what is on?")
        self.stream("mock-a", d["turn_id"])
        tid = d["thread"]["id"]
        turn = self.call(f"/api/assistants/mock-a/threads/{tid}")[1]["turns"][0]
        kinds = [s["kind"] for s in turn["work"]]
        self.assertEqual(kinds, ["text", "tool", "text", "tool"])
        self.assertEqual(turn["work"][0]["text"], "Sure. Let me check the schedule first.")
        self.assertEqual(turn["result"], "I also found one note about the weekly plan. Do you want a short summary of it?")
        self.assertGreaterEqual(turn["worked_ms"], 0)
        self.assertEqual(turn["reply"], "".join(mock_stream.text_chunks()))  # clips still quote the whole reply

    def test_a_turn_with_no_tool_step_has_no_work_and_all_result(self) -> None:
        d = self.turn("mock-a", "show a chart")
        self.stream("mock-a", d["turn_id"])
        turn = self.call(f"/api/assistants/mock-a/threads/{d['thread']['id']}")[1]["turns"][0]
        self.assertEqual((turn["work"], turn["result"], turn["files"]), ([], mock_stream.VIZ_TEXT, []))


class ProducedFileTests(ChatCase):
    def fetch(self, url: str) -> tuple[int, dict[str, str], bytes]:
        try:
            with urllib.request.urlopen(self.base + url, timeout=10) as r:
                return r.status, dict(r.headers), r.read()
        except urllib.error.HTTPError as e:
            return e.code, dict(e.headers), e.read()

    def test_a_produced_text_file_is_linked_with_its_first_lines(self) -> None:
        d = self.turn("mock-a", "what is on?")
        events = self.stream("mock-a", d["turn_id"])
        files = [x for e, x in events if e == "file"]
        self.assertEqual(len(files), 1)
        f = files[0]
        self.assertEqual((f["name"], f["kind"]), ("weekly-plan.md", "text"))
        self.assertEqual(f["preview"].splitlines(), mock_stream.PLAN_FILE[1].decode().splitlines()[:6])
        self.assertEqual(sorted(f), ["kind", "name", "preview", "size", "url"])
        kinds = [e for e, _ in events]
        self.assertLess(kinds.index("tool"), kinds.index("file"))  # after its tool step
        status, headers, body = self.fetch(f["url"])
        self.assertEqual((status, body), (200, mock_stream.PLAN_FILE[1]))
        self.assertEqual(headers["Content-Type"], "text/plain; charset=utf-8")
        self.assertEqual(headers["X-Content-Type-Options"], "nosniff")
        self.assertIn("sandbox", headers["Content-Security-Policy"])
        on_disk = self.run_dir / "mock-a" / "threads" / "files" / d["thread"]["id"] / "weekly-plan.md"
        self.assertTrue(on_disk.is_file())
        self.assertFalse(any(self.doc.rglob("*")))  # nothing under the document root
        self.restart()
        self.assertEqual(self.fetch(f["url"])[0], 200)  # and it outlives a restart

    def test_a_produced_image_is_served_as_an_image(self) -> None:
        d = self.turn("mock-b", "board?")
        f = [x for e, x in self.stream("mock-b", d["turn_id"]) if e == "file"][0]
        self.assertEqual((f["name"], f["kind"]), ("board.png", "image"))
        self.assertNotIn("preview", f)
        status, headers, body = self.fetch(f["url"])
        self.assertEqual((status, headers["Content-Type"], body[:8]), (200, "image/png", b"\x89PNG\r\n\x1a\n"))

    def test_file_routes_refuse_escapes(self) -> None:
        d = self.turn("mock-a", "what is on?")
        self.stream("mock-a", d["turn_id"])
        tid = d["thread"]["id"]
        folder = self.run_dir / "mock-a" / "threads" / "files" / tid
        secret = Path(self.tmp.name) / "outside.txt"
        secret.write_text("outside", encoding="utf-8")
        os.symlink(secret, folder / "link.md")
        for bad in (f"/api/assistants/mock-a/threads/{tid}/files/..%2F..%2F{tid}.json",
                    f"/api/assistants/mock-a/threads/{tid}/files/link.md",
                    f"/api/assistants/mock-a/threads/{tid}/files/.hidden",
                    f"/api/assistants/mock-a/threads/thr_nothere/files/weekly-plan.md",
                    f"/api/assistants/mock-b/threads/{tid}/files/weekly-plan.md",
                    "/api/assistants/mock-a/chat/attachments/att_..%2Fx",
                    "/api/assistants/mock-a/chat/attachments/att_" + "0" * 16):
            status, _, body = self.fetch(bad)
            self.assertEqual(status, 404, bad)
            self.assertNotIn(b"outside", body)

    def test_an_attachment_is_served_for_its_thumbnail_also_after_a_restart(self) -> None:
        png = mock_stream.BOARD_FILE[1]
        status, d = self.call("/api/assistants/mock-a/chat/attach?name=shot.png", raw=png)
        self.assertEqual(status, 200, d)
        self.restart()
        status, headers, body = self.fetch(f"/api/assistants/mock-a/chat/attachments/{d['id']}")
        self.assertEqual((status, headers["Content-Type"], body), (200, "image/png", png))
        status, t = self.call("/api/assistants/mock-a/chat/attach?name=page.html", raw=b"<script>x</script>")
        status, headers, _ = self.fetch(f"/api/assistants/mock-a/chat/attachments/{t['id']}")
        self.assertEqual((status, headers["Content-Type"]), (200, "application/octet-stream"))


TRANSCRIPT_STEPS = r"""
  // #12615: one live turn with a narration, a tool step, a produced file and a result.
  pendingFor = true;
  byId["attach-btn"].disabled = false;
  await (async () => { const f = new File([png(40, 30)], "shot.png"); byId.file.files = [f]; byId.file.onchange(); })(); await tick(); await tick();
  byId.text.value = "make the plan"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const es2 = sources[sources.length - 1];
  await fire(es2, "chunk", { text: "Let me look." });
  await fire(es2, "tool", { state: "running" });
  await fire(es2, "tool", { state: "done" });
  await fire(es2, "file", { name: "weekly-plan.md", size: 40, kind: "text", url: "/api/assistants/uat/threads/thr_x/files/weekly-plan.md", preview: "# Weekly plan\n- Tuesday" });
  await fire(es2, "file", { name: "board.png", size: 83, kind: "image", url: "/api/assistants/uat/threads/thr_x/files/board.png" });
  await fire(es2, "chunk", { text: "The plan is ready." });
  await fire(es2, "done", {});
  await tick();
  const thread = byId.events.children.find((t) => t.dataset.assistant === "uat");
  const evs = thread.children.filter((n) => /\bev\b/.test(n.className));
  const own = evs[evs.length - 2], reply = evs[evs.length - 1];
  const find = (n, f) => { let hit = null; const w = (x) => { if (!hit && f(x)) hit = x; (x.children || []).forEach(w); }; w(n); return hit; };
  const all = (n, f) => { const acc = []; const w = (x) => { if (f(x)) acc.push(x); (x.children || []).forEach(w); }; w(n); return acc; };
  out.owner = { cls: own.className, order: own.children.map((c) => c.className || c.tagName),
    thumbs: all(own, (x) => x.tagName === "img").map((x) => x.src) };
  const fold = find(reply, (x) => x.tagName === "details");
  out.fold = { summary: fold && fold.children[0].textContent, open: !!(fold && fold.open),
    steps: fold ? fold.children[1].children.map((li) => li.textContent) : [] };
  out.reply_order = reply.children.filter((c) => !c.hidden).map((c) => c.tagName === "details" ? "fold" : c.className);
  out.result = find(reply, (x) => x.className === "bubble").textContent;
  out.files = all(reply, (x) => x.tagName === "a").map((a) => [a.textContent, a.href]);
  out.previews = all(reply, (x) => x.className === "fpreview").map((x) => x.textContent);
  out.file_imgs = all(reply, (x) => x.tagName === "img").map((x) => x.src);
  out.header = { title: byId["thread-title"].textContent, host: byId["hdr-host"].textContent, project: byId["hdr-project"].textContent };
  out.placeholder = byId.text.placeholder;
  // A saved turn renders the same way when its thread is opened.
  listBody = { threads: [{ id: "thr_s", assistant: "uat", name: "Saved", project: "notes", parent: null, updated: 1, turn_count: 1 }], assistants: ["uat"] };
  threadBody = { id: "thr_s", assistant: "uat", name: "Saved", project: "notes", project_source: "root", parent: null,
    turns: [{ turn_id: "turn_s", text: "q", attachments: [], reply: "Step one. Done.", viz: null, state: "done",
      work: [{ kind: "text", text: "Step one. " }, { kind: "tool", ms: 1200 }], result: "Done.", worked_ms: 65000,
      files: [{ name: "notes.txt", kind: "text", size: 3, url: "/api/assistants/uat/threads/thr_s/files/notes.txt", preview: "abc" }] }] };
  byId["menu-btn"].onclick(); await tick();
  const row = find(byId["threads-list"], (x) => x.dataset && x.dataset.threadId === "thr_s"); row.onclick(); await tick();
  const saved = thread.children.filter((n) => /\bev\b/.test(n.className)).pop();
  const sfold = find(saved, (x) => x.tagName === "details");
  out.saved = { summary: sfold.children[0].textContent, steps: sfold.children[1].children.map((li) => li.textContent),
    result: find(saved, (x) => x.className === "bubble").textContent, files: all(saved, (x) => x.tagName === "a").map((a) => a.textContent) };
"""


def transcript_harness() -> str:
    # #14350: the page converts an attached picture, so the sample is a PNG and the canvas is a stand-in.
    canvas = "const plain = document.createElement; document.createElement = (tag) => tag === 'canvas' ? canvasNode(plain(tag)) : plain(tag);\n"
    h = BASE_HARNESS.replace("const calls = [];", PHOTO_STUB + canvas + "const calls = []; let listBody = null, threadBody = null, pendingFor = false;")
    h = h.replace("""  if (url.startsWith("/api/threads")) body = { threads: [], assistants: ["uat"] };""",
                  """  if (url.startsWith("/api/threads")) body = listBody || { threads: [], assistants: ["uat"] };
  if (/\\/threads\\/thr_s$/.test(url)) body = threadBody;
  if (pendingFor && /chat\\/attach/.test(url)) body = { id: "att_" + "a".repeat(16), name: "shot.png", size: 3 };
  if (pendingFor && /chat\\/turn$/.test(url)) body = { turn_id: "T9", attachments: [{ id: "att_" + "a".repeat(16), name: "shot.png", size: 3 }], thread: THREAD };""")
    return h.replace("  console.log(JSON.stringify(out));", TRANSCRIPT_STEPS + "  console.log(JSON.stringify(out));")


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class TranscriptClientTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(transcript_harness(), encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60)
        if run.returncode != 0:
            raise AssertionError(run.stderr)
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_the_work_folds_into_one_closed_worked_for_line(self) -> None:
        fold = self.got["fold"]
        self.assertRegex(fold["summary"], r"^Worked for \d+s$")
        self.assertFalse(fold["open"])
        self.assertEqual(len(fold["steps"]), 2)
        self.assertEqual(fold["steps"][0], "Let me look.")
        self.assertRegex(fold["steps"][1], r"^Using a tool · done")

    def test_the_result_is_short_prose_led_by_the_produced_files(self) -> None:
        self.assertEqual(self.got["reply_order"], ["fold", "files", "bubble", "extra", "actions"])  # #12453: actions below
        self.assertEqual(self.got["result"], "The plan is ready.")
        self.assertEqual(self.got["files"], [["weekly-plan.md", "/api/assistants/uat/threads/thr_x/files/weekly-plan.md"],
                                             ["board.png", "/api/assistants/uat/threads/thr_x/files/board.png"]])
        self.assertEqual(self.got["previews"], ["# Weekly plan\n- Tuesday"])
        self.assertEqual(self.got["file_imgs"], ["/api/assistants/uat/threads/thr_x/files/board.png"])

    def test_the_owner_message_is_a_bubble_with_thumbnails_above_it_and_no_row_under_it(self) -> None:
        o = self.got["owner"]
        self.assertIn("owner", o["cls"])
        # #12453: no meta line, no action row under it; #13112: only its send time sits under the bubble.
        self.assertEqual(o["order"], ["thumbs", "bubble", "own-time"])
        self.assertEqual(o["thumbs"], ["/api/assistants/uat/chat/attachments/att_" + "a" * 16])

    def test_the_header_shows_title_host_and_project(self) -> None:
        self.assertEqual(self.got["header"], {"title": "plan the fixture", "host": "host.example.com", "project": "Unsorted"})
        self.assertEqual(self.got["placeholder"], "Message uat\u2026")  # #12453: the assistant, not the host

    def test_a_saved_turn_renders_the_same_fold(self) -> None:
        s = self.got["saved"]
        self.assertEqual(s["summary"], "Worked for 1m 05s")
        self.assertEqual(s["steps"][0], "Step one. ")
        self.assertRegex(s["steps"][1], r"^Using a tool · done")
        self.assertEqual((s["result"], s["files"]), ("Done.", ["notes.txt"]))


# #12453: Chrome 135+ gives every EventTarget a native when() (the Observable API), and the DOM
# turns any non-Node argument of append/replaceChildren into text. The stand-in models both, so a
# stray function in a row shows up here as it did on the live page.
CHROME_DOM = (
    ("  t.append = (...xs) => xs.forEach((x) => t.children.push(typeof x === \"string\" ? text(x) : x));",
     "  t.append = (...xs) => xs.forEach((x) => t.children.push(x && typeof x === \"object\" ? x : text(x)));\n"
     "  t.when = NATIVE_WHEN;"),
    ("function node(tag) {",
     "const NATIVE_WHEN = function when() {}; NATIVE_WHEN.toString = () => \"function when() { [native code] }\";\n"
     "function node(tag) {"),
)

SAVED_THREAD_STEPS = r"""
  // A saved thread shaped like the live one: two turns, each with work, worked_ms and at.
  listBody = { threads: [{ id: "thr_s", assistant: "uat", name: "Saved", project: "notes", parent: null, updated: 1, turn_count: 2 }], assistants: ["uat"] };
  const turn = (id, q, at) => ({ turn_id: id, text: q, attachments: [], reply: "Looked. Done.", viz: null, state: "done", at,
    work: [{ kind: "text", text: "Looked. " }, { kind: "tool", ms: 900 }], result: "Done.", worked_ms: 4200, files: [] });
  threadBody = { id: "thr_s", assistant: "uat", name: "Saved", project: "notes", project_source: "root", parent: null,
    turns: [turn("turn_1", "first question", 1764864000), turn("turn_2", "second question", 1764864060)] };
  byId["menu-btn"].onclick(); await tick();
  const find = (n, f) => { let hit = null; const w = (x) => { if (!hit && f(x)) hit = x; (x.children || []).forEach(w); }; w(n); return hit; };
  find(byId["threads-list"], (x) => x.dataset && x.dataset.threadId === "thr_s").onclick(); await tick();
  const thread = byId.events.children.find((t) => t.dataset.assistant === "uat");
  const evs = thread.children.filter((n) => /\bev\b/.test(n.className));
  out.text = thread.textContent;
  out.evs = evs.map((e) => ({ kind: e.className.split(" ")[1], order: e.children.map((c) => c.tagName === "details" ? "fold" : c.className),
    actions: (e.children.find((c) => c.className === "actions") || { children: [] }).children.map((c) => (c.attrs && c.attrs["aria-label"]) || (c.className || c.tagName) + ":" + c.textContent) }));
  out.clocks = [1764864000, 1764864060].map((t) => new Date(t * 1000).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }));
"""


def saved_thread_harness() -> str:
    h = transcript_harness().replace(TRANSCRIPT_STEPS, SAVED_THREAD_STEPS)
    for old, new in CHROME_DOM:
        assert old in h, old
        h = h.replace(old, new)
    return h


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class SavedThreadInChromeDomTests(unittest.TestCase):
    """#12453: a reopened two-turn thread prints no function text and has no row under the owner's message."""

    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(saved_thread_harness(), encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60)
        if run.returncode != 0:
            raise AssertionError(run.stderr)
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_the_transcript_holds_no_function_text(self) -> None:
        self.assertNotIn("function ", self.got["text"])
        self.assertNotIn("[native code]", self.got["text"])
        self.assertEqual(self.got["text"].count("Worked for 4s"), 2)

    def test_an_owner_message_has_no_row_under_it_and_an_answer_keeps_its_action_row(self) -> None:
        kinds = [e["kind"] for e in self.got["evs"]]
        self.assertEqual(kinds, ["owner", "assistant", "owner", "assistant"])
        for e in self.got["evs"][0::2]:
            self.assertEqual(e["order"], ["bubble", "own-time"], e)  # #13112: the send time, no action row
        for e, clock in zip(self.got["evs"][1::2], self.got["clocks"]):
            self.assertEqual(e["order"], ["fold", "files", "bubble", "extra", "actions"])
            self.assertEqual(e["actions"], ["Copy reply", "Branch from here", "Clip selection", "act-time:" + clock])


if __name__ == "__main__":
    unittest.main(verbosity=2)
