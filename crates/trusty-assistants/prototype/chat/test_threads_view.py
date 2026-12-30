"""The full-screen threads view: projects, parents and children, transcripts (#12616).

Why: any conversation must be found again by recency, by project or by the
thread it branched from, across assistants, and open with its whole
transcript after a restart of the chat server or of the console.
What: ``ThreadRouteTests`` drives the thread routes of an in-process server
over a temp run dir (mock stream, and live against a fake console).
``ThreadsViewClientTests`` runs the page script under Node (the
``test_threads_client.py`` stand-in DOM) for the menu, the two views, the
assistant filter, opening a thread, "New thread" and "Branch from here".
Run: ``python3 -m unittest -v test_threads_view`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any

import console_backend
import mock_stream
from test_live import FakeConsole
from test_threads import ChatCase
from test_threads_client import HARNESS as BASE_HARNESS
from test_threads_client import PAGE


class ThreadRouteTests(ChatCase):
    def test_manual_title_survives_reply_and_restart(self) -> None:
        receipt = self.turn("mock-a", "First message")
        tid = receipt["thread"]["id"]
        route = f"/api/assistants/mock-a/threads/{tid}/name"
        self.assertEqual(self.call(route, {"name": " "})[0], 400)
        self.assertEqual(self.call(route, {"name": "two\nlines"})[0], 400)
        self.assertEqual(self.call(route, {"name": "x" * 201})[0], 400)
        status, summary = self.call(route, {"name": "  New title  "})
        self.assertEqual((status, summary["name"], summary["name_source"]), (200, "New title", "manual"))
        self.stream("mock-a", receipt["turn_id"])  # the mock reply names the thread; the owner's title stays
        self.restart()
        self.assertEqual(self.call("/api/threads")[1]["threads"][0]["name"], "New title")
        self.assertEqual(self.call(route[:-5])[1]["name"], "New title")

    def test_a_child_thread_records_its_parent(self) -> None:
        d = self.turn("mock-a", "hello")
        parent = d["thread"]["id"]
        status, child = self.call("/api/assistants/mock-a/threads", {"parent": parent, "from_turn": d["turn_id"]})
        self.assertEqual(status, 200, child)
        self.assertEqual((child["parent"], child["from_turn"], child["origin"]), (parent, d["turn_id"], "branch"))
        self.assertEqual(child["project"], "Unsorted")  # never asks for a project
        status, task = self.call("/api/assistants/mock-a/threads", {"parent": parent, "origin": "task"})
        self.assertEqual((status, task["origin"], task["parent"]), (200, "task", parent))
        status, _ = self.call("/api/assistants/mock-b/threads", {"parent": parent})  # another assistant's thread
        self.assertEqual(status, 404)
        status, _ = self.call("/api/assistants/mock-a/threads", {"origin": "branch"})  # a branch needs a parent
        self.assertEqual(status, 400)

    def test_branch_from_here_copies_the_transcript_up_to_that_message(self) -> None:
        # #12616: a branch holds the parent's transcript up to and including the chosen message.
        first = self.turn("mock-a", "first question")
        self.stream("mock-a", first["turn_id"])
        tid = first["thread"]["id"]
        second = self.turn("mock-a", "second question", thread=tid)
        self.srv.assistant("mock-a").threads.finish_turn(tid, second["turn_id"], "", None, state="failed", error="neutral failure")
        third = self.turn("mock-a", "third question", thread=tid)
        self.stream("mock-a", third["turn_id"])
        parent = self.call(f"/api/assistants/mock-a/threads/{tid}")[1]

        def branch(turn_id: str, part: str) -> dict[str, Any]:
            status, child = self.call("/api/assistants/mock-a/threads", {"parent": tid, "from_turn": turn_id, "from_part": part})
            self.assertEqual(status, 200, child)
            self.assertEqual((child["parent"], child["from_turn"], child["from_part"], child["origin"]), (tid, turn_id, part, "branch"))
            status, full = self.call(f"/api/assistants/mock-a/threads/{child['id']}")
            self.assertEqual(status, 200, full)
            self.assertEqual(child["turn_count"], len(full["turns"]))
            return full

        on_reply = branch(first["turn_id"], "reply")  # an assistant turn: its reply is included
        self.assertEqual(on_reply["turns"], parent["turns"][:1])
        on_failed = branch(second["turn_id"], "reply")  # a failed turn is a message too
        self.assertEqual(on_failed["turns"], parent["turns"][:2])
        self.assertEqual(on_failed["turns"][1]["state"], "failed")
        on_message = branch(third["turn_id"], "message")  # the owner's message: no reply after it
        self.assertEqual(on_message["turns"][:2], parent["turns"][:2])
        self.assertEqual([on_message["turns"][2][k] for k in ("turn_id", "text", "reply", "state")],
                         [third["turn_id"], "third question", "", "unanswered"])
        self.assertEqual(self.call(f"/api/assistants/mock-a/threads/{tid}")[1], parent)  # the parent is unchanged
        status, _ = self.call("/api/assistants/mock-a/threads", {"parent": tid, "from_turn": "turn_" + "0" * 16})
        self.assertEqual(status, 404)
        status, _ = self.call("/api/assistants/mock-a/threads", {"parent": tid, "from_turn": first["turn_id"], "from_part": "x"})
        self.assertEqual(status, 400)

    def test_new_thread_is_empty_and_listed_newest_first_across_assistants(self) -> None:
        a = self.turn("mock-a", "first")["thread"]["id"]
        status, new = self.call("/api/assistants/mock-b/threads", {})
        self.assertEqual((status, new["turn_count"], new["name"]), (200, 0, "New thread"))
        status, d = self.call("/api/threads")
        self.assertEqual([t["id"] for t in d["threads"]], [new["id"], a])
        self.assertEqual(sorted(d["assistants"]), ["mock-a", "mock-b"])
        self.assertEqual([t["id"] for t in self.call("/api/threads?assistant=mock-a")[1]["threads"]], [a])

    def test_a_thread_opens_with_its_transcript_after_a_restart(self) -> None:
        d = self.turn("mock-a", "hello")
        self.stream("mock-a", d["turn_id"])
        tid = d["thread"]["id"]
        self.restart()
        status, t = self.call(f"/api/assistants/mock-a/threads/{tid}")
        self.assertEqual(status, 200, t)
        self.assertEqual([x["text"] for x in t["turns"]], ["hello"])
        self.assertEqual(t["turns"][0]["reply"], "".join(mock_stream.text_chunks()))
        self.assertEqual(t["name"], mock_stream.SCRIPT_NAME)
        # a clip from a reopened turn still works: the turn is known again
        status, clip = self.call("/api/assistants/mock-a/clips", {"turn_id": d["turn_id"], "excerpt": "Sure."})
        self.assertEqual(status, 200, clip)
        for bad in ("thr_" + "0" * 16, "thr_..%2F..%2Fx", "nothing"):
            self.assertEqual(self.call(f"/api/assistants/mock-a/threads/{bad}")[0], 404, bad)
        self.assertEqual(self.call(f"/api/assistants/mock-b/threads/{tid}")[0], 404)


class LiveTranscriptTests(ChatCase):
    def setUp(self) -> None:
        self.fake = FakeConsole()
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()

    def test_the_transcript_survives_a_console_restart(self) -> None:
        d = self.turn("uat", "plan the fixture")
        self.stream("uat", d["turn_id"])
        tid = d["thread"]["id"]
        self.fake.shutdown()
        self.fake.server_close()
        self.restart()
        status, t = self.call(f"/api/assistants/uat/threads/{tid}")
        self.assertEqual(status, 200, t)
        self.assertEqual(t["turns"][0]["text"], "plan the fixture")
        self.assertTrue(t["turns"][0]["reply"])


VIEW_STEPS = r"""
  // #12616: the full-screen threads view.
  const LIST = [
    { id: "thr_c", assistant: "uat", name: "Child", project: "notes", parent: "thr_p", updated: 5, turn_count: 0 },
    { id: "thr_o", assistant: "other", name: "Other one", project: "Unsorted", parent: null, updated: 4, turn_count: 1 },
    { id: "thr_u", assistant: "uat", name: "Second root", project: "Unsorted", parent: null, updated: 4, turn_count: 1 },
    { id: "thr_p", assistant: "uat", name: "Parent", project: "notes", parent: null, updated: 3, turn_count: 2 },
  ];
  listBody = { threads: LIST, assistants: ["uat", "other"] };
  threadBody = { id: "thr_p", assistant: "uat", name: "Parent", project: "notes", project_source: "root", parent: null,
    turns: [{ turn_id: "turn_p1", text: "old question", attachments: [], reply: "old answer", viz: null, state: "done" }] };
  const label = (n) => n.textContent;
  const flat = (n, depth, acc) => { if (n.dataset && n.dataset.threadId) acc.push("  ".repeat(depth) + n.dataset.threadId);
    (n.children || []).forEach((c) => flat(c, depth + (n.tagName === "ul" ? 1 : 0), acc)); return acc; };
  byId["menu-btn"].onclick(); await tick();
  out.screen_open = byId["threads-screen"].hidden === false;
  out.projects_view = byId["threads-list"].children.map((sec) => label(sec.children[0]) + ": " + flat(sec, 0, []).map((s) => s.trim()).join(","));
  out.projects_rows = byId["threads-list"].children.map((sec) => [label(sec.children[0]), (function r(n, d, acc) {
    if (n.dataset && n.dataset.threadId) acc.push(n.dataset.threadId + "@" + d);
    (n.children || []).forEach((c) => r(c, d + (n.tagName === "ul" ? 1 : 0), acc)); return acc; })(sec, 0, [])]);
  // A branch gets its own project (Unsorted, as the server does); it still sits under its parent.
  listBody = { threads: LIST.map((t) => (t.id === "thr_c" ? { ...t, project: "Unsorted" } : t)), assistants: ["uat", "other"] };
  byId["threads-assistant"].onchange(); await tick();
  out.projects_rows_cross = byId["threads-list"].children.map((sec) => [label(sec.children[0]), (function r(n, d, acc) {
    if (n.dataset && n.dataset.threadId) acc.push(n.dataset.threadId + "@" + d);
    (n.children || []).forEach((c) => r(c, d + (n.tagName === "ul" ? 1 : 0), acc)); return acc; })(sec, 0, [])]);
  listBody = { threads: LIST, assistants: ["uat", "other"] };
  byId["tab-threads"].onclick(); await tick();
  out.threads_view = flat(byId["threads-list"], 0, []);
  // #12616: rows with their count of enclosing lists; "#threads-list ul ul" indents a depth-2 row.
  const rows = (n, depth, acc) => { if (n.dataset && n.dataset.threadId) acc.push(n.dataset.threadId + "@" + depth);
    (n.children || []).forEach((c) => rows(c, depth + (n.tagName === "ul" ? 1 : 0), acc)); return acc; };
  out.threads_rows = rows(byId["threads-list"], 0, []);
  out.filter_options = byId["threads-assistant"].children.map((o) => o.value);
  byId["threads-assistant"].value = "other"; byId["threads-assistant"].onchange(); await tick();
  out.filter_url = calls.filter((c) => c.url.startsWith("/api/threads")).pop().url;
  byId["threads-back"].onclick(); await tick();
  out.back_hidden = byId["threads-screen"].hidden;
  byId["menu-btn"].onclick(); await tick();
  byId["threads-assistant"].value = "uat"; byId["threads-assistant"].onchange(); await tick();
  byId["tab-threads"].onclick(); await tick();
  const rowFor = (id) => { let hit = null; const w = (n) => { if (n.dataset && n.dataset.threadId === id) hit = n; (n.children || []).forEach(w); }; w(byId["threads-list"]); return hit; };
  rowFor("thr_p").onclick(); await tick();
  out.opened = { hidden: byId["threads-screen"].hidden, title: byId["thread-title"].textContent,
    url: calls.filter((c) => /\/threads\/thr_p$/.test(c.url)).map((c) => c.url)[0], text: byId.events.textContent };
  const field = byId["thread-name-edit"];
  field.focus = field.select = field.setCustomValidity = byId["thread-title"].focus = () => {};
  byId["thread-title"].onclick();
  out.editing = { heading: byId["thread-heading"].hidden, field: field.hidden, value: field.value };
  field.value = "Discard";
  await field.onkeydown({ key: "Escape" });
  out.cancelTitle = byId["thread-title"].textContent;
  byId["thread-title"].onclick();
  field.value = "New title";
  await field.onkeydown({ key: "Enter", currentTarget: field, preventDefault() {} });
  out.savedTitle = byId["thread-title"].textContent;
  out.renameBody = calls.find((c) => c.url.endsWith("/threads/thr_p/name")).body;
  byId.text.value = "next"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  out.next_turn_thread = calls.filter((c) => /chat\/turn$/.test(c.url)).pop().body.thread_id;
  await fire(sources[sources.length - 1], "done", {}); await tick();
  // Branch from here on the reopened reply.
  let branch = null; const wb = (n) => { if (n.dataset && n.dataset.branch === "turn_p1") branch = n; (n.children || []).forEach(wb); }; wb(byId.events);
  branch.onclick(); await tick();
  const bpost = calls.filter((c) => /\/threads$/.test(c.url) && c.method === "POST").pop();
  out.branch_post = { url: bpost.url, body: bpost.body };
  out.after_branch = { title: byId["thread-title"].textContent, text: byId.events.textContent };
  // New thread from the view: no project question, an empty transcript.
  byId["menu-btn"].onclick(); await tick();
  byId["threads-new"].onclick(); await tick();
  const npost = calls.filter((c) => /\/threads$/.test(c.url) && c.method === "POST").pop();
  out.new_post = { url: npost.url, body: npost.body };
  out.after_new = { hidden: byId["threads-screen"].hidden, title: byId["thread-title"].textContent, text: byId.events.textContent,
    dialogs: byId["project-dialog"].open };
"""


def view_harness() -> str:
    """The #12617 harness with a view-specific fetch table and the view steps appended."""
    h = BASE_HARNESS.replace("const calls = [];", "const calls = []; let listBody = null, threadBody = null, newN = 0;")
    h = h.replace("""  if (url.startsWith("/api/threads")) body = { threads: [], assistants: ["uat"] };""",
                  """  if (url.startsWith("/api/threads")) body = listBody || { threads: [], assistants: ["uat"] };
  if (url.endsWith("/threads/thr_p/name")) body = { ...threadBody, name: JSON.parse(opts.body).name, name_source: "manual" };
  if (/\\/threads\\/thr_p$/.test(url)) body = threadBody;
  if (/\\/threads$/.test(url) && opts && opts.method === "POST") { newN += 1; const p = JSON.parse(opts.body);
    body = { id: "thr_n" + newN, assistant: "uat", name: "New thread", project: "Unsorted", project_source: "unsorted",
      parent: p.parent || null, origin: p.parent ? "branch" : "owner", turn_count: 0, updated: 9 }; }""")
    h = h.replace('assistants: [{ id: "uat", name: "uat", instructions: "", answering: 0 }] };',
                  'assistants: [{ id: "uat", name: "uat", instructions: "", answering: 0 }, { id: "other", name: "other", instructions: "", answering: 0 }] };', 1)
    return h.replace("  console.log(JSON.stringify(out));", VIEW_STEPS + "  console.log(JSON.stringify(out));")


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ThreadsViewClientTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(view_harness(), encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60)
        if run.returncode != 0:
            raise AssertionError(run.stderr)
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_header_title_can_be_edited_or_cancelled(self) -> None:
        self.assertEqual(self.got["editing"], {"heading": True, "field": False, "value": "Parent"})
        self.assertEqual(self.got["cancelTitle"], "Parent")
        self.assertEqual(self.got["savedTitle"], "New title")
        self.assertEqual(self.got["renameBody"], {"name": "New title"})

    def test_the_menu_opens_a_full_screen_view_and_back_closes_it(self) -> None:
        self.assertTrue(self.got["screen_open"])
        self.assertTrue(self.got["back_hidden"])

    def test_projects_view_groups_threads_newest_first(self) -> None:
        self.assertEqual(self.got["projects_view"], ["notes: thr_p,thr_c", "Unsorted: thr_u"])

    def test_threads_view_nests_children_under_their_parent(self) -> None:
        self.assertEqual(self.got["threads_view"], ["  thr_u", "  thr_p", "    thr_c"])

    def test_both_views_indent_a_child_under_its_parent(self) -> None:
        # #12616 AC2: a root row sits in one list, a child in a list inside it (the indented, bordered
        # "#threads-list ul ul"), directly after its parent, in the Threads and the Projects view.
        self.assertEqual(self.got["threads_rows"], ["thr_u@1", "thr_p@1", "thr_c@2"])
        self.assertEqual(self.got["projects_rows"], [["notes", ["thr_p@1", "thr_c@2"]], ["Unsorted", ["thr_u@1"]]])
        # a child in another project than its parent is still shown under the parent
        self.assertEqual(self.got["projects_rows_cross"], [["notes", ["thr_p@1", "thr_c@2"]], ["Unsorted", ["thr_u@1"]]])
        self.assertRegex(PAGE.read_text(encoding="utf-8"), r"#threads-list ul ul \{ padding-left: [^;]+; border-left: ")

    def test_the_view_spans_assistants_with_a_filter(self) -> None:
        self.assertEqual(self.got["filter_options"], ["uat", "other"])
        self.assertEqual(self.got["filter_url"], "/api/threads?assistant=other")

    def test_selecting_a_thread_opens_its_transcript(self) -> None:
        o = self.got["opened"]
        self.assertTrue(o["hidden"])
        self.assertEqual(o["title"], "Parent")
        self.assertEqual(o["url"], "/api/assistants/uat/threads/thr_p")
        self.assertIn("old question", o["text"])
        self.assertIn("old answer", o["text"])
        self.assertEqual(self.got["next_turn_thread"], "thr_p")

    def test_branch_from_here_starts_a_child_thread(self) -> None:
        self.assertEqual(self.got["branch_post"], {"url": "/api/assistants/uat/threads",
                                                   "body": {"parent": "thr_p", "from_turn": "turn_p1", "from_part": "reply",
                                                            "origin": "branch"}})

    def test_new_thread_asks_for_no_project(self) -> None:
        self.assertEqual(self.got["new_post"], {"url": "/api/assistants/uat/threads", "body": {}})
        self.assertEqual(self.got["after_new"]["text"], "")
        self.assertTrue(self.got["after_new"]["hidden"])
        self.assertFalse(self.got["after_new"]["dialogs"])


BRANCH_STEPS = r"""
  // #12616: "Branch from here" on every assistant turn, failed ones included; #12453: none on owner messages.
  const marks = (n, acc) => { if (n.dataset && n.dataset.branch) acc.push(n.dataset.branch + ":" + n.dataset.branchPart); (n.children || []).forEach((c) => marks(c, acc)); return acc; };
  const evs = (n, acc) => { if (/^ev /.test(n.className || "")) acc.push({ kind: n.className.split(" ")[1], marks: marks(n, []) }); (n.children || []).forEach((c) => evs(c, acc)); return acc; };
  byId.text.value = "will fail"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const failedId = calls.filter((c) => /chat\/turn$/.test(c.url)).length && sources[sources.length - 1].url.split("/").pop();
  out.failed_id = failedId;
  out.before_done = marks(byId.events, []).filter((m) => m.startsWith(failedId + ":"));
  await fire(sources[sources.length - 1], "failure", { error: "neutral failure" });
  await fire(sources[sources.length - 1], "done", {}); await tick();
  out.live = evs(byId.events, []);
  let own = null; const w = (n) => { if (n.dataset && n.dataset.branch === failedId && n.dataset.branchPart === "reply") own = n; (n.children || []).forEach(w); }; w(byId.events);
  if (own) { own.onclick(); await tick(); await tick(); }
  const bpost = calls.filter((c) => /\/threads$/.test(c.url) && c.method === "POST").pop();
  out.post = bpost ? { url: bpost.url, body: bpost.body } : null;
  out.child_get = calls.filter((c) => /\/threads\/thr_b$/.test(c.url)).map((c) => c.url);
  out.child = { title: byId["thread-title"].textContent, text: byId.events.textContent, evs: evs(byId.events, []) };
"""


def branch_harness() -> str:
    """The #12617 harness with a branch POST and the child thread's GET, plus the branch steps."""
    h = BASE_HARNESS.replace("""  if (url.startsWith("/api/threads")) body = { threads: [], assistants: ["uat"] };""",
                             """  if (url.startsWith("/api/threads")) body = { threads: [], assistants: ["uat"] };
  const CHILD = { id: "thr_b", assistant: "uat", name: "plan the fixture", project: "Unsorted", project_source: "unsorted",
    parent: THREAD.id, origin: "branch", updated: 9, created: 9, turn_count: 2 };
  if (/\\/threads$/.test(url) && opts && opts.method === "POST") { const p = JSON.parse(opts.body);
    body = { ...CHILD, from_turn: p.from_turn, from_part: p.from_part }; }
  if (/\\/threads\\/thr_b$/.test(url)) body = { ...CHILD, turns: [
    { turn_id: "turn_c1", text: "copied question", attachments: [], reply: "copied answer", viz: null, state: "done" },
    { turn_id: "turn_c2", text: "copied failure", attachments: [], reply: "", viz: null, state: "failed", error: "neutral" },
    { turn_id: "turn_c3", text: "copied last message", attachments: [], reply: "", viz: null, state: "unanswered" }] };""")
    return h.replace("  console.log(JSON.stringify(out));", BRANCH_STEPS + "  console.log(JSON.stringify(out));")


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class BranchEveryMessageClientTests(unittest.TestCase):
    """#12616: the control is on every assistant turn (#12453: not under owner messages); it opens the child's transcript."""

    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(branch_harness(), encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60)
        if run.returncode != 0:
            raise AssertionError(run.stderr)
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_every_live_answer_offers_branch_from_here_failed_turns_too_and_no_owner_message_does(self) -> None:
        live = [e for e in self.got["live"] if e["kind"] in ("owner", "assistant")]
        self.assertGreaterEqual(len(live), 6, live)  # three sends: two finished, one failed
        for e in live:
            self.assertEqual([m.split(":")[1] for m in e["marks"]], [] if e["kind"] == "owner" else ["reply"], e)
        fid = self.got["failed_id"]
        self.assertEqual(self.got["before_done"], [])  # #12453: nothing under the owner's bubble while the turn runs
        self.assertEqual([m for e in live for m in e["marks"] if m.startswith(fid + ":")], [fid + ":reply"])

    def test_branching_from_a_failed_answer_opens_the_child_with_its_transcript(self) -> None:
        fid = self.got["failed_id"]
        self.assertEqual(self.got["post"], {"url": "/api/assistants/uat/threads", "body": {
            "parent": "thr_" + "1" * 16, "from_turn": fid, "from_part": "reply", "origin": "branch"}})
        self.assertEqual(self.got["child_get"], ["/api/assistants/uat/threads/thr_b"])
        child = self.got["child"]
        self.assertIn("copied question", child["text"])
        self.assertIn("copied answer", child["text"])
        self.assertIn("copied last message", child["text"])
        kinds = [(e["kind"], e["marks"]) for e in child["evs"] if e["kind"] in ("owner", "assistant")]
        self.assertEqual(kinds, [("owner", []), ("assistant", ["turn_c1:reply"]),
                                 ("owner", []), ("assistant", ["turn_c2:reply"]),
                                 ("owner", [])])  # an unanswered message has no assistant turn


if __name__ == "__main__":
    unittest.main(verbosity=2)
