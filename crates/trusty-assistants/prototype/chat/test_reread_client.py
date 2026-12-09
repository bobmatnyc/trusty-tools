"""Page-side checks for the re-read after a lost stream or a return to the page (#13125).

Why: a phone unlock can replace the gateway session mid-turn; the stream then ends without its reply,
although the server saved it. The page must read the thread again rather than call the turn failed.
What: runs the page under the ``test_threads_client`` stand-in DOM with a ``document`` that records its
listeners and a ``visibilityState``; fetch answers from a stand-in thread store. One mode per scenario:
``error`` (a typed turn's stream errors), ``visible`` (a return to the page while a turn runs), ``auth``
(every re-read answers 401) and ``switch`` (another thread opens while a stale thread's re-read waits).
Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_reread_client`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_threads_client import HARNESS, PAGE

PROBE = HARNESS.split("(async () => {\n  new Function(code)();")[0] + r"""
const mode = process.argv[3] || "";
const docL = {};
document.addEventListener = (k, f) => { docL[k] = f; };
document.visibilityState = "visible";
const OTHER = { ...THREAD, id: "thr_" + "2".repeat(16), name: "Second thread", updated: 1 };
const server = { ...THREAD, turns: [] };
const url = "/api/assistants/uat/threads/" + THREAD.id, otherUrl = "/api/assistants/uat/threads/" + OTHER.id;
const reads = () => calls.filter((c) => c.url === url).length;
let hold = null, release = null;
global.fetch = async (path, opts) => {
  calls.push({ url: path });
  if (/chat\/turn$/.test(path)) {
    server.turns.push({ turn_id: "T1", state: "open", text: JSON.parse(opts.body).text, attachments: [] });
    server.updated = 3;
    return { ok: true, status: 200, json: async () => ({ turn_id: "T1", attachments: [], thread: THREAD }) };
  }
  if (path === url) {
    if (mode === "auth" && server.turns.length) return { ok: false, status: 401, json: async () => ({ error: "unauthorized" }) };
    if (hold) await hold;
    return { ok: true, status: 200, json: async () => JSON.parse(JSON.stringify(server)) };
  }
  if (path === otherUrl) return { ok: true, status: 200, json: async () => ({ ...OTHER, turns: [] }) };
  if (path.startsWith("/api/threads")) return { ok: true, status: 200, json: async () => ({ threads: [THREAD, OTHER] }) };
  return { ok: true, status: 200, json: async () => ({ mode: "console", backend: "fixture", default: "uat",
    assistants: [{ id: "uat", name: "uat", instructions: "", answering: 0 }] }) };
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const fails = () => { const o = []; const w = (n) => { if (/\bfail\b/.test(n.className || "")) o.push(n.textContent); (n.children || []).forEach(w); }; w(byId.events); return o; };
const snap = () => ({ text: byId.events.textContent, fails: fails(), send: byId.send.disabled, status: byId.status.textContent,
  activity: byId.activity.dataset.state, title: byId["thread-title"].textContent, reads: reads() });
const show = (state) => { document.visibilityState = state; if (docL.visibilitychange) docL.visibilitychange(); };
(async () => {
  new Function(code)();
  await tick(); await tick(); // the newest thread (THREAD, no turns yet) opens
  out.loaded = byId["thread-title"].textContent;
  if (mode === "switch") {
    show("hidden");
    const realNow = Date.now; Date.now = () => realNow() + 6000; // hidden longer than STALE_MS
    server.turns.push({ turn_id: "T0", state: "done", text: "asked from the laptop", attachments: [], reply: "STALE THREAD REPLY" });
    server.updated = 9;
    hold = new Promise((r) => { release = r; });
    const before = reads();
    show("visible"); await tick();
    Date.now = realNow;
    out.reread = reads() - before;
    byId["menu-btn"].onclick(); await tick();
    let row = null; const w = (n) => { if (n.dataset && n.dataset.threadId === OTHER.id) row = n; (n.children || []).forEach(w); };
    w(byId["threads-list"]);
    row.onclick(); await tick(); await tick();
    release(); await tick(); await tick();
    out.after = snap();
    console.log(JSON.stringify(out)); return;
  }
  byId.text.value = "what is the plan"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const es = sources[sources.length - 1];
  let closed = false; es.close = () => { closed = true; };
  es.onopen(); fire(es, "chunk", { text: "Partial " });
  server.turns[0] = { ...server.turns[0], state: "done", reply: "Recovered reply from the saved turn" };
  const before = reads();
  if (mode === "visible") { show("hidden"); show("visible"); }
  else es.onerror(); // the gateway dropped the stream
  await tick(); await tick();
  out.first = { ...snap(), closed, reread: reads() - before };
  if (mode === "auth") {
    await sleep(1300); out.auth = { ...snap(), reread: reads() - before };
    await sleep(2500); out.later = { ...snap(), reread: reads() - before };
  }
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
"""


def run(mode: str) -> dict:
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "probe.js"
        script.write_text(PROBE, encoding="utf-8")
        proc = subprocess.run(["node", str(script), str(PAGE), mode], capture_output=True, text=True, timeout=60)
    if proc.returncode != 0:
        raise AssertionError(proc.stderr)
    return json.loads(proc.stdout.strip().splitlines()[-1])


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class RereadTests(unittest.TestCase):
    def test_a_typed_turn_whose_stream_errors_gets_its_reply_from_the_re_read(self) -> None:
        f = run("error")["first"]
        self.assertGreaterEqual(f["reread"], 1, "the thread was not read again after the stream error")
        self.assertIn("Recovered reply from the saved turn", f["text"])
        self.assertEqual((f["fails"], f["send"], f["activity"], f["status"]), ([], False, "finished", "turn T1 complete"))

    def test_a_return_to_the_page_re_reads_the_thread_of_a_running_turn(self) -> None:
        f = run("visible")["first"]
        self.assertEqual(f["reread"], 2)  # the one re-read, then the request sync every finished turn runs
        self.assertIn("Recovered reply from the saved turn", f["text"])
        self.assertTrue(f["closed"], "the settled turn's stream stays open")
        self.assertEqual((f["fails"], f["send"], f["activity"]), ([], False, "finished"))

    def test_a_401_on_the_re_read_is_retried_once_then_stops(self) -> None:
        got = run("auth")
        self.assertEqual(got["first"]["reread"], 1)  # the first try; the retry waits FOLLOW_EVERY
        a, later = got["auth"], got["later"]
        # Two follow reads (the try and its one retry); the third is the existing request sync of finish.
        self.assertEqual(a["reread"], 3)
        self.assertEqual(later["reread"], 3, "the page kept reading after the second 401")
        self.assertEqual(len(a["fails"]), 1)
        self.assertIn("Not confirmed: its saved state could not be read (401 unauthorized)", a["fails"][0])
        self.assertNotIn("Recovered reply", a["text"])
        self.assertFalse(a["send"])

    def test_an_answer_for_a_thread_no_longer_open_is_dropped(self) -> None:
        got = run("switch")
        self.assertEqual(got["loaded"], "plan the fixture")
        self.assertEqual(got["reread"], 1, "a return after a long hide did not re-read the open thread")
        a = got["after"]
        self.assertEqual(a["title"], "Second thread")
        self.assertNotIn("STALE THREAD REPLY", a["text"])


if __name__ == "__main__":
    unittest.main()
