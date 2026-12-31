"""Page-side checks for the tab-session snapshot cache (#12453).

Why: a reload must paint the last open thread from ``sessionStorage`` before
the server answers, then replace it with the server's answer; a snapshot
holding a turn still open must never be shown, and Send stays held until the
server confirms the thread: a 404 drops a drawn snapshot from view and storage,
any other read failure keeps Send held over it.
What: runs the page under the ``test_threads_client`` stand-in DOM with a
stub ``sessionStorage`` and ``requestAnimationFrame``; fetch answers from a
test-only table. Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_chat_cache`` from this directory.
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
const OTHER = { ...THREAD, id: "thr_" + "2".repeat(16), name: "Second thread", updated: 1 };
const done = { turn_id: "turn1", state: mode === "open" ? "open" : "done", text: "Earlier question", attachments: [],
  reply: "Saved answer" };
const saved = { ...THREAD, turns: [done] };
const url = "/api/assistants/uat/threads/" + THREAD.id, otherUrl = "/api/assistants/uat/threads/" + OTHER.id;
let data = JSON.stringify([["selected", { aid: "uat", tid: THREAD.id }], ["assistants", [{ id: "uat", name: "Keeper" }]],
  [url, saved], ["/api/threads?assistant=" + THREAD.assistant, { threads: [THREAD, OTHER] }]]);
global.sessionStorage = { getItem: () => data, setItem: (_, value) => { data = value; } };
let afterPaint = null, releaseOther = null;
global.requestAnimationFrame = (fn) => { afterPaint = fn; };
const plain = global.fetch;
// "early": the server holds a turn the snapshot lacks, and its first read waits until released.
const server = { ...saved, turns: [{ ...done, reply: "Updated answer" },
  { turn_id: "turn2", state: "done", text: "Asked elsewhere", attachments: [], reply: "Server-only answer" }] };
let releaseFresh = null;
const held = mode === "early" ? new Promise((r) => { releaseFresh = r; }) : null;
global.fetch = async (path, opts) => {
  calls.push({ url: path });
  if (path === url && (mode === "gone" || mode === "down")) {
    const status = mode === "gone" ? 404 : 503;
    return { ok: false, status, json: async () => ({ error: mode === "gone" ? "no such thread" : "unavailable" }) };
  }
  if (path === url && mode === "early") { await held; return { ok: true, status: 200, json: async () => JSON.parse(JSON.stringify(server)) }; }
  if (mode === "early" && /chat\/turn$/.test(path)) {
    const body = JSON.parse(opts.body), id = "turn" + (server.turns.length + 1);
    server.turns.push({ turn_id: id, state: "done", text: body.text, attachments: [], reply: "Fresh reply" });
    return { ok: true, status: 200, json: async () => ({ turn_id: id, attachments: [], thread: THREAD }) };
  }
  if (path === url) return { ok: true, status: 200, json: async () => ({ ...saved, turns: [{ ...done, state: "done", reply: "Updated answer" }] }) };
  if (path === otherUrl) { await new Promise((r) => { releaseOther = r; }); return { ok: true, status: 200, json: async () => ({ ...OTHER, turns: [] }) }; }
  if (path.startsWith("/api/threads")) return new Promise(() => {}); // the list never answers: only its snapshot paints
  return plain(path, opts);
};
(async () => {
  new Function(code)();
  out.restored = { fetches: calls.length, text: (byId.events || { textContent: "" }).textContent, title: byId["thread-title"].textContent, streams: sources.length };
  if (mode === "open") { console.log(JSON.stringify(out)); return; }
  afterPaint(); await tick(); await tick();
  const stored = () => (JSON.parse(data).find(([k]) => k === url) || [null, null])[1];
  if (mode === "gone" || mode === "down") {
    out.failed = { send: byId.send.disabled, text: byId.events.textContent, title: byId["thread-title"].textContent,
      stored: !!stored(), status: byId.status.textContent };
    console.log(JSON.stringify(out)); return;
  }
  if (mode === "early") {
    const submit = () => { byId.text.value = "Asked here"; byId.compose.onsubmit({ preventDefault() {} }); };
    const posts = () => calls.filter((c) => /chat\/turn$/.test(c.url)).length;
    out.early = { held: byId.send.disabled };
    submit(); await tick();
    out.early.before = posts();
    releaseFresh(); await tick();
    if (!posts()) { submit(); await tick(); }
    const es = sources[sources.length - 1];
    await fire(es, "chunk", { text: "Fresh reply" }); await fire(es, "done", {}); await tick(); await tick();
    Object.assign(out.early, { text: byId.events.textContent, stored: stored().turns.map((t) => t.reply) });
    console.log(JSON.stringify(out)); return;
  }
  out.refreshed = { text: byId.events.textContent, stored: JSON.parse(data).find(([k]) => k === url)[1].turns[0].reply };
  byId["menu-btn"].onclick(); await tick();
  out.list = byId["threads-list"].textContent;
  const rowFor = (id) => { let hit = null; const w = (n) => { if (n.dataset && n.dataset.threadId === id) hit = n; (n.children || []).forEach(w); }; w(byId["threads-list"]); return hit; };
  rowFor(OTHER.id).onclick(); await tick();
  out.opening = byId.send.disabled;
  releaseOther(); await tick();
  out.opened = { send: byId.send.disabled, title: byId["thread-title"].textContent,
    selected: JSON.parse(data).find(([k]) => k === "selected")[1] };
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
"""


def run(mode: str = "") -> dict:
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "probe.js"
        script.write_text(PROBE, encoding="utf-8")
        proc = subprocess.run(["node", str(script), str(PAGE), mode], capture_output=True, text=True, timeout=60)
    if proc.returncode != 0:
        raise AssertionError(proc.stderr)
    return json.loads(proc.stdout.strip().splitlines()[-1])


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ChatCacheTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.got = run()

    def test_a_reload_paints_the_saved_thread_before_any_request(self) -> None:
        r = self.got["restored"]
        self.assertEqual(r["fetches"], 0)
        self.assertIn("Saved answer", r["text"])
        self.assertEqual(r["title"], "plan the fixture")

    def test_the_server_answer_replaces_the_snapshot_and_is_saved(self) -> None:
        self.assertIn("Updated answer", self.got["refreshed"]["text"])
        self.assertNotIn("Saved answer", self.got["refreshed"]["text"])
        self.assertEqual(self.got["refreshed"]["stored"], "Updated answer")

    def test_the_thread_list_paints_from_its_snapshot(self) -> None:
        self.assertIn("Second thread", self.got["list"])

    def test_an_uncached_thread_holds_the_composer_until_it_opens(self) -> None:
        self.assertTrue(self.got["opening"])
        o = self.got["opened"]
        self.assertEqual((o["send"], o["title"]), (False, "Second thread"))
        self.assertEqual(o["selected"], {"aid": "uat", "tid": "thr_" + "2" * 16})

    def test_a_snapshot_with_an_open_turn_is_never_shown(self) -> None:
        r = run("open")["restored"]
        self.assertEqual((r["title"], r["streams"]), ("", 0))  # no thread drawn, no turn resumed from the snapshot

    def test_a_snapshot_the_server_does_not_confirm_never_takes_a_send(self) -> None:
        # #12453: 404 drops the stale thread from view and storage; any other failure keeps Send held over it.
        gone = run("gone")["failed"]
        self.assertNotIn("Saved answer", gone["text"])
        self.assertEqual((gone["title"], gone["stored"], gone["send"]), ("Untitled thread", False, False))
        self.assertIn("thread open failed: 404", gone["status"])
        down = run("down")["failed"]
        self.assertIn("Saved answer", down["text"])
        self.assertTrue(down["send"], "Send must stay held over a snapshot the server did not confirm")
        self.assertIn("thread open failed: 503", down["status"])

    def test_a_send_on_a_restored_snapshot_waits_for_the_server_and_lands_in_it(self) -> None:
        # #12453: no turn is posted before the fresh read lands; the view and the snapshot then hold every turn.
        e = run("early")["early"]
        self.assertTrue(e["held"])
        self.assertEqual(e["before"], 0, "a send went out before the server's read landed")
        self.assertIn("Server-only answer", e["text"])
        self.assertIn("Fresh reply", e["text"])
        self.assertEqual(e["stored"], ["Updated answer", "Server-only answer", "Fresh reply"])
