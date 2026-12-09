"""The new-build bar: the server's build id and the page's reload offer (#12453).

Why: the owner asked that a running page learn of a rebuild and ask before it
reloads. The page must never reload on its own, must not lose typed text
without saying so, and must not nag again for a build the owner put off.
What: ``BuildIdTests`` reads ``/api/build`` and ``/`` from an in-process mock
server and runs ``build_id.compute`` over a temp folder of fixture files.
``ReloadClientTests`` runs the page script under Node (the
``test_threads_client.py`` stand-in DOM) with a stamped id; the test fires the
page's 30 s check itself and answers ``/api/build`` from a fixed sequence.
A second run without a stamped id checks that no check is scheduled.
Run: ``python3 -m unittest -v test_reload`` from this directory.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import tempfile
import unittest
import urllib.request
from pathlib import Path
from typing import Any

import build_id
from test_threads import ChatCase
from test_threads_client import HARNESS as BASE_HARNESS
from test_threads_client import PAGE


class BuildIdTests(ChatCase):
    def test_the_build_route_and_the_served_page_carry_the_same_id(self) -> None:
        status, d = self.call("/api/build")
        self.assertEqual(status, 200)
        self.assertRegex(d["build"], r"^[0-9a-f]{12}$")
        self.assertEqual(self.call("/api/build")[1], d)  # fixed at start
        with urllib.request.urlopen(self.base + "/", timeout=10) as r:
            page = r.read().decode("utf-8")
        self.assertIn(f'<meta name="ta-build" id="ta-build" content="{d["build"]}">', page)

    def test_the_id_follows_the_served_files_and_ignores_test_files(self) -> None:
        with tempfile.TemporaryDirectory(prefix="ta-build-") as d:
            folder = Path(d)
            (folder / "static").mkdir()
            (folder / "static" / "index.html").write_text("<p>one</p>", encoding="utf-8")
            (folder / "server.py").write_text("x = 1\n", encoding="utf-8")
            (folder / "test_server.py").write_text("y = 1\n", encoding="utf-8")
            first = build_id.compute(folder)
            self.assertEqual(build_id.compute(folder), first)
            (folder / "test_server.py").write_text("y = 2\n", encoding="utf-8")
            self.assertEqual(build_id.compute(folder), first)
            (folder / "static" / "index.html").write_text("<p>two</p>", encoding="utf-8")
            second = build_id.compute(folder)
            self.assertNotEqual(second, first)
            (folder / "server.py").write_text("x = 2\n", encoding="utf-8")
            self.assertNotIn(build_id.compute(folder), (first, second))


# The stand-in DOM of test_threads_client.py; the fetch table, timers and reload below are this test's own.
DOM = BASE_HARNESS[: BASE_HARNESS.index("const calls = [];")]
HARNESS = DOM + r"""
const stamped = process.argv[3] === "stamped";
if (stamped) document.getElementById("ta-build").content = "b1";
const calls = [], checks = [];
let reloads = 0;
global.location.reload = () => { reloads += 1; };
const realTimeout = setTimeout;
global.setTimeout = (f, ms) => (ms === 30000 ? checks.push(f) : realTimeout(f, ms));
const BUILDS = ["b1", "b2", "throw", "b2", "b3"];
global.fetch = async (url) => {
  calls.push(url);
  let body = { mode: "console", backend: "fixture", default: "uat", assistants: [{ id: "uat", name: "UAT Helper", instructions: "", answering: 0 }] };
  if (url === "/api/build") { const b = BUILDS.shift(); if (b === "throw") throw new Error("connection refused"); body = { build: b }; }
  else if (url.startsWith("/api/threads")) body = { threads: [], assistants: ["uat"], projects: [] };
  else if (url === "/api/docs/roots") body = { roots: [] };
  return { ok: true, status: 200, json: async () => body };
};
const tick = () => new Promise((r) => realTimeout(r, 30));
const check = async () => { checks.shift()(); await tick(); };
const $ = (id) => document.getElementById(id);
const snap = () => ({ bar: !$("update-bar").hidden, chip: !$("update-chip").hidden, note: $("update-note").textContent,
  reload: $("update-reload").textContent, reloads, text: $("text").value, pending: checks.length });
const type = (s) => { $("text").value = s; $("text").l.input(); };
const out = {};
(async () => {
  new Function(code)();
  await tick(); await tick();
  out.start = snap();
  if (!stamped) { out.build_calls = calls.filter((u) => u === "/api/build").length; console.log(JSON.stringify(out)); return; }
  await check(); out.same = snap();
  await check(); out.shown = snap();
  $("update-later").onclick(); out.later = snap();
  await check(); out.failed_check = snap();
  await check(); out.same_build_again = snap();
  $("update-chip").onclick(); out.chip = snap();
  type("half a message"); out.typed = snap();
  $("update-reload").onclick(); out.first_click = snap();
  $("update-reload").onclick(); out.second_click = snap();
  $("update-later").onclick();
  await check(); out.next_build = snap();
  type(""); $("update-reload").onclick(); out.empty_click = snap();
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
"""


def run_page(stamped: bool) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(HARNESS, encoding="utf-8")
        args = ["node", str(script), str(PAGE)] + (["stamped"] if stamped else [])
        run = subprocess.run(args, capture_output=True, text=True, timeout=60)
    if run.returncode != 0:
        raise AssertionError(run.stderr)
    return json.loads(run.stdout.strip().splitlines()[-1])


class ReloadMarkupTests(unittest.TestCase):
    def test_the_bar_sits_in_the_composer_form_outside_the_more_popover(self) -> None:
        page = PAGE.read_text(encoding="utf-8")
        form = re.search(r'<form id="compose">.*?</form>', page, re.S).group(0)
        for id_ in ("update-bar", "update-reload", "update-later", "update-chip"):
            self.assertIn(f'id="{id_}"', form)
        self.assertIn('<meta name="ta-build" id="ta-build" content="">', page)


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ReloadClientTests(unittest.TestCase):
    got: dict[str, Any]
    unstamped: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        cls.got = run_page(stamped=True)
        cls.unstamped = run_page(stamped=False)

    def test_a_page_with_no_stamped_id_never_checks(self) -> None:
        self.assertEqual((self.unstamped["start"]["pending"], self.unstamped["build_calls"]), (0, 0))

    def test_the_same_build_shows_nothing(self) -> None:
        self.assertEqual(self.got["start"]["pending"], 1)
        self.assertEqual((self.got["same"]["bar"], self.got["same"]["chip"], self.got["same"]["pending"]), (False, False, 1))

    def test_a_new_build_shows_the_bar_and_never_reloads_by_itself(self) -> None:
        self.assertEqual((self.got["shown"]["bar"], self.got["shown"]["reload"], self.got["shown"]["reloads"]), (True, "Reload", 0))

    def test_later_hides_the_bar_for_that_build_and_leaves_a_button(self) -> None:
        for step in ("later", "failed_check", "same_build_again"):
            self.assertEqual((self.got[step]["bar"], self.got[step]["chip"]), (False, True), step)
        self.assertEqual(self.got["failed_check"]["pending"], 1)  # a refused check asks again later
        self.assertEqual((self.got["chip"]["bar"], self.got["chip"]["chip"]), (True, False))

    def test_typed_text_is_named_and_reload_asks_once_before_it_acts(self) -> None:
        self.assertEqual(self.got["typed"]["note"], "Reloading clears the message you are typing.")
        first = self.got["first_click"]
        self.assertEqual((first["reloads"], first["reload"], first["text"]), (0, "Reload anyway", "half a message"))
        self.assertIn("will be lost", first["note"])
        self.assertEqual(self.got["second_click"]["reloads"], 1)

    def test_a_newer_build_shows_the_bar_again_and_empty_text_reloads_at_once(self) -> None:
        self.assertEqual((self.got["next_build"]["bar"], self.got["next_build"]["reload"]), (True, "Reload"))
        self.assertEqual(self.got["empty_click"]["reloads"], 2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
