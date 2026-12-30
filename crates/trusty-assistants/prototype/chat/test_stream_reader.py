"""The page's turn stream reader, and the stand-in stream every page test shares (#14098).

Why: only a fetch can send ``X-TA-Progress``, so the page reads its turn
stream with its own reader in place of the browser's ``EventSource``.
What: ``STREAM_STUB`` is the one stand-in for a turn stream. It answers each
``/chat/stream/`` fetch with a real streaming ``Response`` and passes every
other call to the test's own ``global.fetch``, so a fired event goes through
the page's real reader. ``fire``, ``open``, ``refuse``, ``drop`` and ``end``
return once the page has handled what they sent. ``ReaderTests`` runs the
reader alone (the page's ``turn-stream`` block) over raw bytes;
``PageStreamTests`` runs the whole page through each way a stream ends.
Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_stream_reader`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from typing import Any

PAGE = Path(__file__).resolve().parent / "static" / "index.html"

STREAM_STUB = r"""
const sources = []; // every turn stream the page asked for, in order
const settled = async () => { for (let i = 0; i < 60; i++) await null; }; // the page's reads run; no timer does
class StubStream {
  constructor(url, opts) {
    this.url = String(url); this.headers = (opts && opts.headers) || {}; this.closed = false; this.body = null;
    this.response = new Promise((yes, no) => { this.answer = yes; this.reject = no; });
    const signal = opts && opts.signal;
    if (signal) signal.addEventListener("abort", () => { this.closed = true; this.fail(signal.reason); });
  }
  fail(err) { this.reject(err); if (this.body) { try { this.body.error(err); } catch (e) { /* already ended */ } } }
  start() {
    if (this.body || this.closed) return;
    const body = new ReadableStream({ start: (c) => { this.body = c; } });
    this.answer(new Response(body, { status: 200, headers: { "Content-Type": "text/event-stream" } }));
  }
  open() { this.start(); return settled(); }
  bytes(b) { this.start(); if (!this.closed) this.body.enqueue(b); return settled(); }
  refuse(status) { this.answer(new Response('{"error":"refused"}', { status, headers: { "Content-Type": "application/json" } })); return settled(); }
  drop() { this.fail(new TypeError("network error")); return settled(); } // the connection is lost
  end() { this.start(); if (!this.closed) this.body.close(); return settled(); } // the server closes; no done event
}
const fire = (s, event, data) => s.bytes(new TextEncoder().encode("event: " + event + "\ndata: " + JSON.stringify(data) + "\n\n"));
{
  const wrap = (inner) => (url, opts) => {
    if (!/\/chat\/stream\/[^/]+$/.test(String(url))) return inner(url, opts);
    const s = new StubStream(url, opts); sources.push(s); return s.response;
  };
  let outer = wrap(globalThis.fetch);
  Object.defineProperty(globalThis, "fetch", { configurable: true, get: () => outer, set: (f) => { outer = wrap(f); } });
}
"""


def reader_source() -> str:
    """The page's own reader, the block between its ``turn-stream`` markers."""
    page = PAGE.read_text(encoding="utf-8")
    return page.split("// turn-stream:begin", 1)[1].split("// turn-stream:end", 1)[0]


def run_node(script: str, *args: str) -> Any:
    with tempfile.TemporaryDirectory() as d:
        file = Path(d) / "run.js"
        file.write_text(script, encoding="utf-8")
        run = subprocess.run(["node", str(file), *args], capture_output=True, text=True, timeout=60)
    if run.returncode != 0:
        raise AssertionError(run.stderr)
    return json.loads(run.stdout.strip().splitlines()[-1])


def page_events(url: str) -> list[tuple[str, dict[str, Any]]]:
    """The events the page's reader hears from a running server's stream, up to ``done``."""
    got = run_node("//" + reader_source() + r"""
      const got = [], es = openTurnStream(process.argv[2]);
      for (const k of ["progress", "inference", "tool", "chunk", "failure", "done"]) es.addEventListener(k, (e) => {
        got.push([k, JSON.parse(e.data)]); if (k === "done") { es.close(); console.log(JSON.stringify(got)); } });
      es.onerror = () => { console.error("the stream was lost"); process.exit(1); };""", url)
    return [(name, data) for name, data in got]


READER_STEPS = r"""
const enc = new TextEncoder(), out = {};
const KINDS = ["message", "chunk", "tool", "done"];
function start() {
  const log = [], es = openTurnStream("/api/assistants/uat/chat/stream/T1");
  KINDS.forEach((k) => es.addEventListener(k, (e) => log.push([k, e.data])));
  es.onopen = () => log.push(["open"]); es.onerror = () => log.push(["error"]);
  return { es, log, src: sources[sources.length - 1] };
}
// Two texts with 2-, 3- and 4-byte characters, a comment, two data lines and a named event with no space.
const WIRE = [": a comment", "", "event: chunk", 'data: {"text":"caf\u00e9 \u20ac"}', "", ":", "event:tool", "data:one", "data: two", "data:  three", "",
  "id: 7", "retry: 5", "unknown: x", "event: done", "data: \u{1F600}", "", "event: tool", "", "data", "", "event: chunk", "data: no blank line after"];
(async () => {
  for (const [name, eol] of [["lf", "\n"], ["crlf", "\r\n"], ["cr", "\r"]]) {
    const all = enc.encode(WIRE.join(eol) + eol), seen = new Set();
    for (let cut = 0; cut <= all.length; cut++) { // every split of the bytes into two network chunks
      const s = start();
      await s.src.bytes(all.slice(0, cut)); await s.src.bytes(all.slice(cut)); await s.src.end();
      seen.add(JSON.stringify(s.log));
    }
    const s = start();
    for (const b of all) await s.src.bytes(new Uint8Array([b])); // and one byte at a time
    await s.src.end(); seen.add(JSON.stringify(s.log));
    out[name] = [...seen].map((x) => JSON.parse(x));
  }
  let s = start(); out.headers = s.src.headers;
  await s.src.refuse(410); await tick(); out.refused = { log: s.log, closed: s.src.closed };
  s = start(); s.src.answer(new Response("<p>", { status: 200, headers: { "Content-Type": "text/html" } })); await settled();
  out.not_a_stream = { log: s.log, closed: s.src.closed };
  s = start(); await s.src.drop(); out.never_opened = { log: s.log, closed: s.src.closed };
  let before = sources.length;
  s = start(); await fire(s.src, "chunk", 1); await s.src.drop(); await tick();
  out.lost = { log: s.log, closed: s.src.closed, requests: sources.length - before };
  s = start(); s.es.close(); await tick(); out.closed_first = { log: s.log, closed: s.src.closed };
  s = start(); s.es.addEventListener("done", () => { s.log.push(["done"]); s.es.close(); });
  await s.src.bytes(enc.encode("event: done\ndata: 1\n\nevent: chunk\ndata: late\n\n")); await fire(s.src, "chunk", "later"); await tick();
  out.closed_on_done = { log: s.log, closed: s.src.closed };
  const thrown = []; process.on("uncaughtException", (e) => thrown.push(e.message));
  s = start(); s.es.addEventListener("tool", () => { throw new Error("bad event"); });
  await fire(s.src, "tool", 1); await fire(s.src, "chunk", 2); await tick();
  out.bad_listener = { log: s.log, thrown };
  s.es.close();
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ReaderTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        cls.got = run_node(STREAM_STUB + "const tick = () => new Promise((r) => setTimeout(r, 20));\n//"
                           + reader_source() + READER_STEPS)

    def test_every_split_of_the_bytes_gives_the_same_events_for_each_line_ending(self) -> None:
        want = [["open"], ["chunk", '{"text":"caf\u00e9 \u20ac"}'], ["tool", "one\ntwo\n three"], ["done", "\N{GRINNING FACE}"],
                ["message", ""], ["error"]]  # an event with no data, and one with no blank line after it, are not sent
        for eol in ("lf", "crlf", "cr"):
            self.assertEqual(self.got[eol], [want], eol)

    def test_the_request_asks_for_the_step_stream(self) -> None:
        self.assertEqual(self.got["headers"], {"Accept": "text/event-stream", "X-TA-Progress": "1"})

    def test_a_refused_or_wrong_answer_is_one_error_with_no_open(self) -> None:
        for key in ("refused", "not_a_stream", "never_opened"):
            self.assertEqual(self.got[key], {"log": [["error"]], "closed": True}, key)

    def test_a_lost_stream_is_one_error_and_is_never_asked_for_again(self) -> None:
        self.assertEqual(self.got["lost"], {"log": [["open"], ["chunk", "1"], ["error"]], "closed": True, "requests": 1})

    def test_a_closed_stream_sends_nothing_more(self) -> None:
        self.assertEqual(self.got["closed_first"], {"log": [], "closed": True})
        self.assertEqual(self.got["closed_on_done"], {"log": [["open"], ["done"]], "closed": True})

    def test_a_listener_that_throws_is_reported_and_the_stream_goes_on(self) -> None:
        self.assertEqual(self.got["bad_listener"], {"log": [["open"], ["chunk", "2"]], "thrown": ["bad event"]})


PAGE_STEPS = r"""
  const realFetch = global.fetch, OTHER = { ...THREAD, id: "thr_" + "2".repeat(16), name: "Second thread", updated: 1 };
  const thread = () => byId.events.children.find((t) => t.dataset.assistant === "uat");
  const last = () => sources[sources.length - 1];
  const count = (re) => calls.filter((c) => re.test(c.url)).length;
  const posts = () => count(/chat\/turn$/), cancels = () => count(/chat\/cancel\//);
  let turnId = "", state = "open";
  global.fetch = async (url, opts) => {
    const r = await realFetch(url, opts), answer = (body) => ({ ok: true, status: 200, json: async () => body });
    if (url.endsWith("/threads/" + THREAD.id)) return answer({ ...THREAD, turns: [{ turn_id: turnId, text: "q", attachments: [], state,
      reply: state === "done" ? "Saved reply." : "", result: state === "done" ? "Saved reply." : "" }] });
    if (url.endsWith("/threads/" + OTHER.id)) return answer({ ...OTHER, turns: [] });
    if (url.startsWith("/api/threads")) return answer({ threads: [THREAD, OTHER], assistants: ["uat"], projects: [] });
    return r;
  };
  const run = async (name, how) => {
    const s0 = sources.length, p0 = posts(), c0 = cancels();
    state = "open";
    byId.text.value = name; byId.compose.onsubmit({ preventDefault() {} }); await tick();
    turnId = last().url.split("/").pop();
    await how(last());
    const during = last().closed;
    state = "done"; // the server finishes the turn; the page's next re-read finds it
    await new Promise((r) => setTimeout(r, 1200));
    out[name] = { streams: sources.length - s0, posts: posts() - p0, cancels: cancels() - c0, closed_at_once: during, closed: last().closed,
      stop_hidden: byId["stop-btn"].hidden, send: byId.send.disabled, activity: byId.activity.dataset.state,
      reply: thread().children[thread().children.length - 1].textContent };
  };
  await run("end", async (s) => { await fire(s, "chunk", { text: "Streamed." }); await fire(s, "done", {}); });
  await run("refused", (s) => s.refuse(410));
  await run("lost", async (s) => { await fire(s, "chunk", { text: "Partial " }); await s.drop(); });
  await run("cut", async (s) => { await fire(s, "chunk", { text: "Partial " }); await s.end(); });
  await run("stop", async (s) => { await fire(s, "chunk", { text: "Partial " }); byId["stop-btn"].onclick(); await fire(s, "chunk", { text: "LATE" }); });
  out.open = sources.filter((s) => !s.closed).length;

  // The owner opens another thread while a turn runs: the turn ends in its own thread, never in the one now open.
  const s0 = sources.length, p0 = posts();
  state = "open"; byId.text.value = "leave"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  turnId = last().url.split("/").pop();
  await fire(last(), "chunk", { text: "Partial " });
  byId["menu-btn"].onclick(); await tick();
  let row = null; const w = (n) => { if (n.dataset && n.dataset.threadId === OTHER.id) row = n; (n.children || []).forEach(w); };
  w(byId["threads-list"]);
  row.onclick(); await tick(); await tick();
  await fire(last(), "chunk", { text: "FOR THE FIRST THREAD" }); await fire(last(), "done", {}); await tick();
  out.left = { title: byId["thread-title"].textContent, text: byId.events.textContent, closed: last().closed,
    streams: sources.length - s0, posts: posts() - p0, send: byId.send.disabled, stop_hidden: byId["stop-btn"].hidden };
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class PageStreamTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        from test_threads_client import HARNESS  # it imports STREAM_STUB from here

        marker = "  console.log(JSON.stringify(out));"
        cls.got = run_node(HARNESS[: HARNESS.index("  out.before = ")] + PAGE_STEPS + HARNESS[HARNESS.index(marker):], str(PAGE))

    def test_each_way_a_stream_ends_settles_the_turn_once_with_its_reader_closed(self) -> None:
        for key, reply in (("end", "Streamed."), ("refused", "Saved reply."), ("lost", "Saved reply."),
                           ("cut", "Saved reply."), ("stop", "Saved reply.")):
            g = self.got[key]
            self.assertEqual((g["streams"], g["posts"], g["cancels"]), (1, 1, int(key == "stop")), f"{key}: sent once, streamed once")
            self.assertEqual((g["closed_at_once"], g["closed"]), (True, True), key)
            self.assertEqual((g["stop_hidden"], g["send"], g["activity"]), (True, False, "finished"), key)
            self.assertIn(reply, g["reply"], key)
            self.assertNotIn("LATE", g["reply"], key)
        self.assertEqual(self.got["open"], 0)

    def test_a_turn_left_for_another_thread_never_writes_into_it(self) -> None:
        g = self.got["left"]
        self.assertEqual((g["title"], g["closed"], g["streams"], g["posts"]), ("Second thread", True, 1, 1))
        self.assertEqual((g["send"], g["stop_hidden"]), (False, True))
        self.assertNotIn("FOR THE FIRST THREAD", g["text"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
