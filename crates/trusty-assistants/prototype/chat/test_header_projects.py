"""The assistant header, switching to the last used thread, and project titles (#12453).

Why: the owner asked for the assistant on screen as the chat's header, with a
switch to another assistant; a switch opens that assistant's last used
thread, an unnamed thread shows as untitled, and an assistant with no thread
opens a new untitled one; each project shows a formal title and its home
folder, read from the existing ``ta`` project registry (Architect ruling: no
new store, the registry read-only).
What: ``RegistryTests`` runs ``project_registry.entries`` on a fixture
registry in a temp home (no real paths). ``ProjectRouteTests`` reads
``/api/projects`` and ``/api/threads`` from an in-process mock server with and
without that registry. ``HeaderClientTests`` runs the page script under Node
(the ``test_threads_client.py`` stand-in DOM) over three assistants: one with
two threads, one whose only thread has no name yet, one with none; the
Projects tab lists every project, a registry project with no thread too,
and ``Unsorted`` has no path line (#12453).
Run: ``python3 -m unittest -v test_header_projects`` from this directory.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from typing import Any

import project_registry
from test_threads import ChatCase
from test_threads_client import HARNESS as BASE_HARNESS
from test_threads_client import PAGE


def write_registry(home: Path, entries: dict[str, dict[str, Any]]) -> None:
    """A ``projects.json`` in the Rust registry's layout: entries keyed by path."""
    reg = home / project_registry.REGISTRY
    reg.parent.mkdir(parents=True, exist_ok=True)
    reg.write_text(json.dumps(entries), encoding="utf-8")


def entry(path: Path, name: str, status: str = "active") -> dict[str, Any]:
    return {"path": str(path), "name": name, "last_run": None, "status": status, "pm_count": 0,
            "is_self": False, "manually_registered": False}


class RegistryTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="ta-registry-")
        self.addCleanup(tmp.cleanup)
        self.top = Path(os.path.realpath(tmp.name))
        self.home = self.top / "home"
        self.notes = self.home / "work" / "notes"
        self.notes.mkdir(parents=True)
        self.outside = self.top / "outside" / "tools"
        paths = {
            "notes": (self.notes, "Fixture Notes Project", "active"),
            "report": (self.home / "elsewhere" / "report", "Quarterly Report", "idle"),
            "old": (self.home / "old", "Old Project", "removed"),
            "dup1": (self.home / "a" / "dup", "Dup A", "active"),
            "dup2": (self.home / "b" / "dup", "Dup B", "active"),
            "unsorted": (self.home / "Unsorted", "Never Joined", "active"),
            "tools": (self.outside, "Shared Tools", "active"),
        }
        write_registry(self.home, {str(p): entry(p, n, s) for p, n, s in paths.values()})

    def run_entries(self, names: list[str]) -> dict[str, tuple[str, Any]]:
        got = project_registry.entries(names, [("notes", str(self.notes))], self.home)
        self.assertEqual([e["name"] for e in got], list(dict.fromkeys(names)))
        return {e["name"]: (e["title"], e["path"]) for e in got}

    def test_a_document_root_takes_the_registry_name_and_a_home_relative_path(self) -> None:
        self.assertEqual(self.run_entries(["notes"])["notes"], ("Fixture Notes Project", "~/work/notes"))

    def test_another_label_joins_by_folder_name_and_a_folder_outside_home_stays_absolute(self) -> None:
        got = self.run_entries(["report", "tools"])
        self.assertEqual(got["report"], ("Quarterly Report", "~/elsewhere/report"))
        self.assertEqual(got["tools"], ("Shared Tools", str(self.outside)))

    def test_unjoined_labels_keep_their_label_and_no_path(self) -> None:
        got = self.run_entries(["Unsorted", "old", "dup", "nothing"])
        for name in ("Unsorted", "old", "dup", "nothing"):  # never, removed, two folders, no entry
            self.assertEqual(got[name], (name, None), name)

    def test_no_registry_or_a_bad_one_gives_labels_only(self) -> None:
        (self.home / project_registry.REGISTRY).unlink()
        self.assertEqual(self.run_entries(["notes"])["notes"], ("notes", None))
        (self.home / project_registry.REGISTRY).write_text("{not json", encoding="utf-8")
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            self.assertEqual(self.run_entries(["notes"])["notes"], ("notes", None))
        self.assertIn("unreadable", err.getvalue())
        self.assertEqual(project_registry.entries(["notes"], [("notes", str(self.notes))], None),
                         [{"name": "notes", "title": "notes", "path": None}])

    def test_every_adds_each_unjoined_registry_project(self) -> None:
        # #12453: the Projects tab lists registry projects with no thread; removed ones stay out.
        got = project_registry.entries(["notes", "Unsorted", "dup"], [("notes", str(self.notes))], self.home, every=True)
        self.assertEqual(got[:3], project_registry.entries(["notes", "Unsorted", "dup"], [("notes", str(self.notes))], self.home))
        self.assertEqual([(e["name"], e["title"], e["path"]) for e in got[3:]], [
            ("~/a/dup", "Dup A", "~/a/dup"), ("~/b/dup", "Dup B", "~/b/dup"),
            ("~/Unsorted", "Never Joined", "~/Unsorted"), ("report", "Quarterly Report", "~/elsewhere/report"),
            ("tools", "Shared Tools", str(self.outside))])
        self.assertEqual(project_registry.entries(["notes"], [], None, every=True),
                         [{"name": "notes", "title": "notes", "path": None}])

    def test_the_registry_is_never_written(self) -> None:
        reg = self.home / project_registry.REGISTRY
        before = (reg.read_bytes(), reg.stat().st_mtime_ns)
        self.run_entries(["notes", "report", "Unsorted"])
        self.assertEqual((reg.read_bytes(), reg.stat().st_mtime_ns), before)


class ProjectRouteTests(ChatCase):
    def test_projects_and_the_thread_list_carry_title_and_home_path(self) -> None:
        home = Path(os.path.realpath(self.tmp.name))
        garden = home / "work" / "garden"
        write_registry(home, {"k": entry(Path(os.path.realpath(self.doc)), "Fixture Notes Project"),
                              "g": entry(garden, "Fixture Garden Project"), "r": entry(home / "gone", "Gone", "removed")})
        self.srv.registry_home = home
        status, d = self.call("/api/assistants/mock-a/projects")
        self.assertEqual(status, 200)
        self.assertEqual(d["projects"], [e["name"] for e in d["entries"]])
        by = {e["name"]: e for e in d["entries"]}
        self.assertEqual(by["notes"], {"name": "notes", "title": "Fixture Notes Project", "path": "~/notes"})
        self.assertEqual(by["Unsorted"], {"name": "Unsorted", "title": "Unsorted", "path": None})
        self.call("/api/assistants/mock-a/threads", {})
        status, d = self.call("/api/threads")
        self.assertEqual(status, 200)
        by = {e["name"]: e for e in d["projects"]}
        self.assertEqual(set(by), {"notes", "Unsorted", "garden"})  # #12453: garden has no thread; removed stays out
        self.assertEqual(by["notes"]["path"], "~/notes")
        self.assertEqual(by["garden"], {"name": "garden", "title": "Fixture Garden Project", "path": "~/work/garden"})
        self.assertNotIn("garden", self.call("/api/assistants/mock-a/projects")[1]["projects"])  # the move dialog is unchanged

    def test_without_a_registry_home_a_project_is_its_label(self) -> None:
        status, d = self.call("/api/assistants/mock-a/projects")
        self.assertEqual(status, 200)
        self.assertTrue(all(e["title"] == e["name"] and e["path"] is None for e in d["entries"]), d)


# The stand-in DOM and EventSource of test_threads_client.py; the fetch table below is this test's own.
DOM = BASE_HARNESS[: BASE_HARNESS.index("const calls = [];")]
HARNESS = DOM + r"""
const calls = [];
const T = (aid, n, name, src, updated) => ({ id: "thr_" + String(n).repeat(16), assistant: aid, name, name_source: src,
  project: "notes", project_source: "root", parent: null, created: 1, updated, turn_count: 0 });
const LISTS = { uat: [T("uat", 2, "Newest plan", "model", 9), T("uat", 1, "Older plan", "model", 3)],
  other: [T("other", 3, "New thread", "new", 5)], empty: [] };
const ENTRIES = [{ name: "notes", title: "Fixture Notes Project", path: "~/work/notes" }, { name: "Unsorted", title: "Unsorted", path: null }];
const LISTED = [...ENTRIES, { name: "garden", title: "Fixture Garden Project", path: "~/work/garden" }]; // #12453: no thread yet
global.fetch = async (url, opts) => {
  calls.push({ url, method: (opts && opts.method) || "GET", body: opts && typeof opts.body === "string" ? JSON.parse(opts.body) : null });
  let body = { mode: "console", backend: "fixture", default: "uat", assistants: [
    { id: "uat", name: "UAT Helper", instructions: "", answering: 0 }, { id: "other", name: "Other One", instructions: "", answering: 0 },
    { id: "empty", name: "Empty One", instructions: "", answering: 0 }] };
  const list = /^\/api\/threads\?assistant=(\w+)$/.exec(url);
  const one = /^\/api\/assistants\/(\w+)\/threads\/(thr_\w+)$/.exec(url);
  if (list) body = { threads: LISTS[list[1]], assistants: [list[1]], projects: LISTED };
  else if (url === "/api/threads") body = { threads: [...LISTS.uat, ...LISTS.other], assistants: ["uat", "other", "empty"], projects: LISTED };
  else if (one) body = { ...LISTS[one[1]].find((t) => t.id === one[2]), turns: [] };
  else if (/\/projects$/.test(url)) body = { projects: ["notes", "Unsorted"], entries: ENTRIES };
  else if (/chat\/turn$/.test(url)) body = { turn_id: "T1", attachments: [], thread: T("empty", 4, "hello there", "first-message", 11) };
  else if (url === "/api/docs/roots") body = { roots: [] };
  return { ok: true, status: 200, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 30));
// #12453 (MB183c): the switch is a tab strip in bar 1; the selected tab is the one with aria-selected.
const sel = document.getElementById("assistant");
const tabOf = (aid) => sel.children.find((t) => t.dataset.aid === aid);
const pick = async (aid) => { sel.onclick({ target: { closest: () => tabOf(aid) } }); await tick(); await tick(); };
const selected = () => (sel.children.find((t) => t.attrs["aria-selected"] === "true") || { dataset: {} }).dataset.aid;
const snap = () => ({ value: selected(), title: byId["thread-title"].textContent });
const threadOf = (aid) => byId.events.children.find((t) => t.dataset.assistant === aid);
const out = {};
(async () => {
  new Function(code)();
  await tick(); await tick();
  out.options = sel.children.map((t) => [t.dataset.aid, t.children.find((c) => c.className === "ab-label").textContent]);
  out.load = snap();
  out.placeholders = [byId.text.placeholder];
  await pick("other"); out.other = snap(); out.placeholders.push(byId.text.placeholder);
  await pick("empty"); out.empty = { ...snap(), turns: threadOf("empty").children.length };
  byId.text.value = "hello there"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  out.empty_send = calls.find((c) => /chat\/turn$/.test(c.url)).body;
  await pick("uat"); out.back = snap();
  out.opened = calls.filter((c) => /\/threads\/thr_/.test(c.url)).map((c) => c.url);
  out.history_calls = calls.filter((c) => /chat\/history/.test(c.url)).length;
  byId["menu-btn"].onclick(); await tick();
  // A step that throws records its error, so each test fails on its own assertion.
  const read = (f) => { try { return f(); } catch (e) { return "error: " + e.message; } };
  const label = (n) => [n._text, n.children.map((c) => [c.className, c.textContent])];
  out.project_heads = read(() => byId["threads-list"].children.map((s) => label(s.children[0])));
  out.rows = []; const walk = (n) => { if (n.className === "tname") out.rows.push(n.textContent); (n.children || []).forEach(walk); };
  walk(byId["threads-list"]);
  // #12453: an assistant with no thread still lists every project.
  byId["threads-assistant"].value = "empty"; byId["threads-assistant"].onchange(); await tick();
  out.empty_heads = read(() => byId["threads-list"].children.map((s) => label(s.children[0])));
  byId["threads-back"].onclick();
  byId["project-btn"].onclick(); await tick();
  out.dialog = read(() => byId["project-list"].children.map((li) => label(li.children[0].children[0])));
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
"""


class HeaderMarkupTests(unittest.TestCase):
    def test_the_assistant_switch_heads_the_page_outside_the_thread_header(self) -> None:
        # #12453 (MB183c): the switch is a tablist in bar 1, above the thread header, not in it or in More.
        page = PAGE.read_text(encoding="utf-8")
        bar = re.search(r'<div id="assistant-bar">.*?</div>\s*</div>', page, re.S).group(0)
        self.assertIn('<div id="assistant" role="tablist"', bar)
        self.assertLess(page.index('id="assistant-bar"'), page.index("<header>"))
        header = re.search(r"<header>.*?</header>", page, re.S).group(0)
        self.assertNotIn('id="assistant"', header)
        self.assertNotIn("<select", re.search(r'<div id="hdr-thread">.*?</h1>', page, re.S).group(0))


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class HeaderClientTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(HARNESS, encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60)
        if run.returncode != 0:
            raise AssertionError(run.stderr)
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_the_header_names_the_assistant_and_lists_the_others(self) -> None:
        self.assertEqual(self.got["options"], [["uat", "UAT Helper"], ["other", "Other One"], ["empty", "Empty One"]])
        self.assertEqual(self.got["load"]["value"], "uat")

    def test_the_message_box_names_the_selected_assistant_not_the_host(self) -> None:
        # #12453: the display name the page already has; the harness host is host.example.com.
        self.assertEqual(self.got["placeholders"], ["Message UAT Helper\u2026", "Message Other One\u2026"])

    def test_a_switch_opens_the_last_used_thread_and_keeps_it_on_return(self) -> None:
        self.assertEqual(self.got["load"]["title"], "Newest plan")
        self.assertEqual(self.got["back"], {"value": "uat", "title": "Newest plan"})
        self.assertEqual(self.got["opened"], ["/api/assistants/uat/threads/thr_" + "2" * 16,
                                              "/api/assistants/other/threads/thr_" + "3" * 16])

    def test_an_unnamed_thread_shows_as_untitled(self) -> None:
        self.assertEqual(self.got["other"], {"value": "other", "title": "Untitled thread"})
        self.assertIn("Untitled thread", self.got["rows"])
        self.assertNotIn("New thread", self.got["rows"])

    def test_an_assistant_with_no_thread_opens_a_new_untitled_one(self) -> None:
        self.assertEqual(self.got["empty"], {"value": "empty", "title": "Untitled thread", "turns": 0})
        self.assertNotIn("thread_id", self.got["empty_send"])  # the first message makes the thread
        self.assertEqual(self.got["history_calls"], 0)

    def test_projects_show_a_title_and_the_home_path(self) -> None:
        self.assertEqual(self.got["project_heads"][0], ["Fixture Notes Project", [["ppath", "~/work/notes"]]])
        self.assertEqual(self.got["dialog"][0], ["Fixture Notes Project", [["ppath", "~/work/notes"]]])

    def test_the_projects_tab_lists_every_project_a_threadless_one_too(self) -> None:
        # #12453: after the projects with threads, every other listed project, the registry's included.
        rest = [["Unsorted", []], ["Fixture Garden Project", [["ppath", "~/work/garden"]]]]
        self.assertEqual(self.got["project_heads"][1:], rest)
        self.assertEqual(self.got["empty_heads"], [["Fixture Notes Project", [["ppath", "~/work/notes"]]], *rest])

    def test_unsorted_has_no_path_line(self) -> None:
        # #12453: Unsorted is never a folder, so it no longer says "home directory not set".
        self.assertEqual(self.got["dialog"][1:], [["Unsorted", []]])


if __name__ == "__main__":
    unittest.main(verbosity=2)
