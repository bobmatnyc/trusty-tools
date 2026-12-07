"""Status-line check for the chat page: it follows the selected assistant.

Why: after switching back to a cached thread the bottom status still read
"2 earlier turns from instance cto-test" from another assistant (#12453, MB1796).
What: runs the page's own script under Node against a stand-in DOM and fetch.
Two assistants; ``uat`` has a saved thread, ``other`` has none, so it opens an
untitled one (#12453). Each switch must leave the status computed from the
selected assistant's own state. Skipped when
``node`` is not installed.

Run: ``python3 -m unittest -v test_status_switch`` from this directory.
"""

from __future__ import annotations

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
function el() {
  const o = { children: [], dataset: {}, style: {}, hidden: false, textContent: "", value: "",
    classList: { add() {}, remove() {} } };
  return new Proxy(o, { get(t, k) {
    if (k in t) return t[k];
    if (typeof k === "symbol") return undefined;
    return () => el();
  } });
}
const byId = {};
global.document = { getElementById: (id) => (byId[id] = byId[id] || el()), createElement: () => el(),
  createElementNS: () => el(), createTextNode: (t) => ({ textContent: t }) };
global.window = global;
global.EventSource = function () { return { addEventListener() {}, close() {} }; };
const saved = { id: "thr_" + "1".repeat(16), assistant: "uat", name: "Saved", name_source: "model", project: "p", updated: 1,
  turns: [{ turn_id: "t1", at: "09:00", text: "q1", attachments: [], reply: "a1", state: "done" }] };
const calls = [];
global.fetch = async (url) => {
  calls.push(url);
  const list = /^\/api\/threads\?assistant=(\w+)$/.exec(url);
  const body = list ? { threads: list[1] === "uat" ? [saved] : [] }
    : url === "/api/assistants/uat/threads/" + saved.id ? saved
    : { mode: "console", backend: "console", default: "uat",
        assistants: [{ id: "uat", name: "Uat", instructions: "", answering: 0 },
                     { id: "other", name: "Other", instructions: "", answering: 0 }] };
  return { ok: true, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 20));
const status = () => byId.status.textContent;
// #12453 (MB183c): the switch is a tab strip; a click on a tab reaches its delegated handler.
const pick = (aid) => byId.assistant.onclick({ target: { closest: () => ({ dataset: { aid } }) } });
const out = [];
(async () => {
  new Function(code)();
  await tick();
  out.push(["first load of uat", status()]);
  pick("other"); await tick();
  out.push(["switch to other (no turns)", status()]);
  pick("uat"); await tick();
  out.push(["back to cached uat", status()]);
  pick("other"); await tick();
  out.push(["back to cached other", status()]);
  out.push(["thread list fetches", String(calls.filter((c) => c.startsWith("/api/threads?")).length)]);
  console.log(JSON.stringify(out));
})();
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class StatusFollowsSelectionTests(unittest.TestCase):
    def test_status_is_recomputed_from_the_selected_assistant_on_every_switch(self) -> None:
        import json

        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(HARNESS)
            run = subprocess.run(
                ["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=30, check=False
            )
        self.assertEqual(run.returncode, 0, run.stderr)
        got = dict(json.loads(run.stdout.strip().splitlines()[-1]))
        self.assertEqual(got["first load of uat"], "opened thread")
        self.assertEqual(got["switch to other (no turns)"], "")
        self.assertEqual(got["back to cached uat"], "opened thread")
        self.assertEqual(got["back to cached other"], "")
        self.assertEqual(got["thread list fetches"], "2", "cached threads are not reloaded")


if __name__ == "__main__":
    unittest.main()
