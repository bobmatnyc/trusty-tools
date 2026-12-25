"""The chat page's Stop control, in headless Chrome (#12984).

Why: the cancel route worked, but the page offered no way to reach it while
an answer ran; route tests passed and missed that gap.
What: ``run_probe`` serves the chat page from an in-process server whose
test-only handler adds ``/probe.html`` (the page in an iframe, driven through
the DOM), ``/probe-state`` (the fake console's ask flags), ``/probe-release``
(the fake console answers) and ``POST /probe-result`` (the probe's record).
Chrome runs headless until the record arrives. ``HeldConsole`` is a console
whose ask answers only on release and records when the chat server hangs up.
``LiveStopTests`` stops a running live ask; ``MockStopTests`` stops a mock
turn mid-text and reloads; ``FinishedStopTests`` (the page script under Node)
covers a Stop that reaches a turn the server already finished; ``ResumedStopTests``
(also under Node) a Stop after a resumed turn's stream error, and an unknown saved state.
Limits: one width; skipped without Chrome (or Node for the page-script test).
Run: ``python3 -m unittest -v test_stop_browser`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Optional

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import server  # noqa: E402
from test_layout import chrome  # noqa: E402
from test_threads_client import HARNESS as BASE_HARNESS  # noqa: E402
from test_threads_client import PAGE  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None

ANSWER = "The held answer arrived after the reload."
WAIT = 90.0

# Shared probe helpers: the page in an iframe, waits with a bound, and one snapshot of the composer and turns.
PROBE_HEAD = r"""<!doctype html><html><body>
<iframe id="f" style="width:1000px;height:900px;border:0" src="/"></iframe>
<script>
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const W = () => document.getElementById("f").contentWindow;
const D = () => W().document;
const $ = (id) => D().getElementById(id);
async function until(what, cond, ms = 15000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { try { if (cond()) return; } catch (e) { /* page not ready */ } await sleep(50); }
  throw new Error("timed out waiting for " + what);
}
const state = async () => (await fetch("/probe-state")).json();
const thread = () => [...D().querySelectorAll(".thread")].find((t) => !t.hidden);
const replies = () => [...thread().querySelectorAll(".ev.assistant")];
const snap = () => {
  const r = replies(), last = r[r.length - 1];
  return { stop_hidden: $("stop-btn").hidden, send_disabled: $("send").disabled, text_disabled: $("text").disabled,
    activity: $("activity").dataset.state, replies: r.length, streaming: D().querySelectorAll(".ev.streaming").length,
    last: last ? last.querySelector(".bubble").textContent : null,
    interrupted: last ? last.querySelectorAll(".interrupted").length : 0,
    failures: thread().querySelectorAll(".failure, .ev.fail").length };
};
const ready = () => until("the page to load", () => $("send") && !$("send").disabled && thread());
// #12984: a reload is done once openLatest has drawn the thread's turn, not after a fixed wait.
const shown = () => until("the turn to show", () => thread() && replies().length >= 1);
async function reload(wait = ready) {
  const f = document.getElementById("f");
  await new Promise((r) => { f.addEventListener("load", r, { once: true }); W().location.reload(); });
  await wait();
}
async function sendText(s) { $("text").value = s; $("send").click(); }
const out = {};
async function finish(steps) {
  try { await steps(); } catch (e) { out.error = String(e && e.stack || e); }
  await fetch("/probe-result", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(out) });
}
"""

LIVE_STOP = PROBE_HEAD + r"""
addEventListener("load", () => finish(async () => {
  await ready();
  out.idle = snap();
  await sendText("a long question");
  const end = Date.now() + 15000;
  while (!(await state()).asked) { if (Date.now() > end) throw new Error("the console never got the ask"); await sleep(50); }
  await until("Stop to show", () => !$("stop-btn").hidden);
  out.running = snap();
  $("stop-btn").click();
  await until("the turn to settle", () => $("stop-btn").hidden && !$("send").disabled);
  out.stopped = snap();
  out.console = await state();
  const t = await (await fetch("/api/threads?assistant=uat")).json();
  const item = await (await fetch("/api/assistants/uat/threads/" + t.threads[0].id)).json();
  out.saved = item.turns.map((x) => x.state);
  await reload(shown);
  out.reloaded = snap();
}));
</script></body></html>"""

MOCK_STOP = PROBE_HEAD + r"""
addEventListener("load", () => finish(async () => {
  await ready();
  await sendText("hello");
  await until("reply text", () => D().querySelector(".ev.streaming .stream") && D().querySelector(".ev.streaming .stream").textContent.trim());
  $("stop-btn").click();
  await until("the turn to settle", () => $("stop-btn").hidden && !$("send").disabled);
  out.stopped = snap();
  out.stopped_ev = replies()[0].textContent;
  const t = await (await fetch("/api/threads?assistant=mock-a")).json();
  out.saved = (await (await fetch("/api/assistants/mock-a/threads/" + t.threads[0].id)).json()).turns;
  await reload(shown);
  out.reloaded = snap();
  out.reloaded_ev = replies()[0].textContent;
}));
</script></body></html>"""


class HeldConsole(ThreadingHTTPServer):
    """A console that lists ``uat``; its ask answers ``ANSWER`` on ``release`` and sets ``closed`` on a hang-up."""

    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), HeldHandler)
        self.asked = threading.Event()
        self.closed = threading.Event()
        self.release = threading.Event()


class HeldHandler(BaseHTTPRequestHandler):
    server: HeldConsole

    def log_message(self, *_args: Any) -> None:
        pass

    def _reply(self, status: int, body: dict[str, Any]) -> None:
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self) -> None:  # noqa: N802
        if self.path == "/api/console/assistants":
            self._reply(200, {"instances": [{"id": "uat"}]})
            return
        self._reply(404, {"error": "not served by this fake"})

    def do_POST(self) -> None:  # noqa: N802
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self.connection.settimeout(0.1)
        self.server.asked.set()
        while not self.server.release.is_set():
            try:
                if self.connection.recv(1) == b"":  # EOF: the chat server closed the ask
                    self.server.closed.set()
                    return
            except TimeoutError:
                continue
            except OSError:
                self.server.closed.set()
                return
        self.connection.settimeout(None)
        self._reply(200, {"instance": "uat", "answer": ANSWER})


class ProbeHandler(server.ChatHandler):
    """The chat handler plus the probe's own routes; ``probe``, ``console`` and ``record`` are set per run."""

    probe = ""
    console: Optional[HeldConsole] = None
    record: dict[str, Any] = {}
    got = threading.Event()

    def do_GET(self) -> None:  # noqa: N802
        if self.path == "/probe.html":
            self._send_bytes(200, self.probe.encode("utf-8"), "text/html; charset=utf-8")
        elif self.path == "/probe-state":
            c = self.console
            self._json(200, {"asked": bool(c and c.asked.is_set()), "closed": bool(c and c.closed.is_set())})
        elif self.path == "/probe-release":
            if self.console is not None:
                self.console.release.set()
            self._json(200, {})
        else:
            super().do_GET()

    def do_POST(self) -> None:  # noqa: N802
        if self.path != "/probe-result":
            super().do_POST()
            return
        ProbeHandler.record.update(json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0")))))
        self._json(200, {})
        ProbeHandler.got.set()


def run_probe(probe: str, live: bool, delay: float = 0.0) -> tuple[dict[str, Any], Optional[HeldConsole]]:
    """Serve the chat page (live against a ``HeldConsole``, else mock), run ``probe`` in Chrome, answer its record."""
    fake = HeldConsole() if live else None
    if fake is not None:
        threading.Thread(target=fake.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix="ta-stop-ui-") as d:
        backend = console_backend.ConsoleBackend(port=fake.server_address[1]) if fake else None
        srv = server.make_server(port=0, delay=delay, run_dir=Path(d) / "run", backend=backend)
        srv.RequestHandlerClass = ProbeHandler
        ProbeHandler.probe, ProbeHandler.console, ProbeHandler.record = probe, fake, {}
        ProbeHandler.got = threading.Event()
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        url = "http://127.0.0.1:%d/probe.html" % srv.server_address[1]
        browser = subprocess.Popen(
            [chrome(), "--headless=new", "--disable-gpu", "--no-first-run", "--no-default-browser-check",
             "--use-mock-keychain", "--password-store=basic", "--disable-extensions", f"--user-data-dir={d}/profile",
             "--window-size=1200,1000", url],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            arrived = ProbeHandler.got.wait(WAIT)
        finally:
            browser.terminate()
            try:
                browser.wait(10)
            except subprocess.TimeoutExpired:
                browser.kill()
                browser.wait(10)
            if fake is not None:
                fake.release.set()
            srv.shutdown()
            srv.server_close()
            if fake is not None:
                fake.shutdown()
                fake.server_close()
    assert arrived, "the probe never reported"
    return dict(ProbeHandler.record), fake


@unittest.skipUnless(chrome(), "Chrome is not installed")
class LiveStopTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        cls.got, _ = run_probe(LIVE_STOP, live=True)

    def test_stop_is_absent_while_no_turn_runs(self) -> None:
        self.assertNotIn("error", self.got)
        self.assertTrue(self.got["idle"]["stop_hidden"])
        self.assertTrue(self.got["stopped"]["stop_hidden"])

    def test_stop_shows_while_a_turn_runs_and_send_stays_disabled(self) -> None:
        self.assertNotIn("error", self.got)
        self.assertEqual((self.got["running"]["stop_hidden"], self.got["running"]["send_disabled"]), (False, True))

    def test_stop_ends_the_live_ask_through_the_cancel_route_and_saves_it_interrupted(self) -> None:
        self.assertNotIn("error", self.got)
        self.assertTrue(self.got["console"]["closed"], "the console ask stayed open after Stop")
        self.assertEqual(self.got["saved"], ["interrupted"])

    def test_after_stop_the_composer_accepts_input_and_the_turn_shows_interrupted(self) -> None:
        self.assertNotIn("error", self.got)
        stopped = self.got["stopped"]
        self.assertEqual((stopped["send_disabled"], stopped["text_disabled"]), (False, False))
        self.assertEqual((stopped["activity"], stopped["interrupted"], stopped["failures"], stopped["streaming"]),
                         ("stopped", 1, 0, 0))

    def test_a_reload_after_stop_shows_the_turn_interrupted_once(self) -> None:
        self.assertNotIn("error", self.got)
        r = self.got["reloaded"]
        self.assertEqual((r["replies"], r["interrupted"], r["streaming"], r["stop_hidden"], r["failures"]), (1, 1, 0, True, 0))


@unittest.skipUnless(chrome(), "Chrome is not installed")
class MockStopTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        cls.got, _ = run_probe(MOCK_STOP, live=False, delay=0.6)

    def test_a_stopped_turn_keeps_its_stored_partial_text_live_and_after_reload(self) -> None:
        self.assertNotIn("error", self.got)
        (turn,) = self.got["saved"]
        self.assertEqual(turn["state"], "interrupted")
        self.assertTrue(turn["reply"].strip(), "the stopped turn stored no partial text")
        self.assertNotIn("Do you want a short summary", turn["reply"], "the turn ran to its end")
        for when in ("stopped", "reloaded"):
            self.assertEqual((self.got[when]["interrupted"], self.got[when]["failures"], self.got[when]["streaming"]), (1, 0, 0), when)
            self.assertIn(turn["result"].strip(), self.got[when + "_ev"], when)
        self.assertEqual(self.got["reloaded"]["replies"], 1)


# The stand-in DOM of test_threads_client.py; the fetch table is this test's own: the server already finished
# the turn (cancel answers done, the thread holds the reply) while the page has not had its done event.
FINISHED = BASE_HARNESS[: BASE_HARNESS.index("const calls = [];")] + r"""
const TID = "thr_" + "2".repeat(16);
const THREAD = { id: TID, assistant: "uat", name: "q", name_source: "first-message", project: "Unsorted",
  project_source: "unsorted", parent: null, updated: 2, created: 1, turn_count: 1 };
const calls = [];
global.fetch = async (url, opts) => {
  calls.push(url);
  let body = { mode: "console", backend: "fixture", default: "uat", assistants: [{ id: "uat", name: "uat", instructions: "", answering: 0 }] };
  if (/chat\/turn$/.test(url)) body = { turn_id: "T1", attachments: [], thread: THREAD };
  else if (/chat\/cancel\/T1$/.test(url)) body = { turn_id: "T1", state: "done" };
  else if (url.endsWith("/threads/" + TID)) body = { ...THREAD, turns: [{ turn_id: "T1", text: "q", attachments: [], state: "done", reply: "the finished answer", result: "the finished answer" }] };
  else if (url.startsWith("/api/threads")) body = { threads: [], assistants: ["uat"], projects: [] };
  else if (url === "/api/docs/roots") body = { roots: [] };
  return { ok: true, status: 200, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 30));
const $ = (id) => document.getElementById(id);
const out = {};
(async () => {
  new Function(code)();
  await tick();
  $("text").value = "q"; $("compose").onsubmit({ preventDefault() {} }); await tick();
  out.running = { stop_hidden: $("stop-btn").hidden, send: $("send").disabled };
  $("stop-btn").onclick(); await tick(); await tick();
  const evs = $("events").children.flatMap((t) => t.children);
  out.after = { stop_hidden: $("stop-btn").hidden, send: $("send").disabled, activity: $("activity").dataset.state,
    text: evs.map((e) => e.textContent).join("|"), fails: evs.filter((e) => /\bfail\b/.test(e.className)).length,
    cancel: calls.filter((u) => /chat\/cancel\/T1$/.test(u)).length };
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class FinishedStopTests(unittest.TestCase):
    def test_stop_on_a_turn_the_server_finished_shows_its_reply_and_no_error(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(FINISHED, encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60, check=False)
        self.assertEqual(run.returncode, 0, run.stderr)
        got = json.loads(run.stdout.strip().splitlines()[-1])
        self.assertEqual(got["running"], {"stop_hidden": False, "send": True})
        after = got["after"]
        self.assertEqual((after["stop_hidden"], after["send"], after["activity"], after["fails"], after["cancel"]),
                         (True, False, "finished", 0, 1))
        self.assertIn("the finished answer", after["text"])
        self.assertNotIn("nterrupted", after["text"])
        self.assertNotIn("failed", after["text"])


# #12984/#12985: a reload found T1 open; its stream answers 410 (onerror), then Stop is pressed twice. The
# thread read answers `open` for the load and two re-reads, then LATER. Each thread read is timed; a read
# after the settle (the request sync) is not a re-read.
RESUMED = BASE_HARNESS[: BASE_HARNESS.index("const calls = [];")] + r"""
const LATER = __LATER__;
const TID = "thr_" + "3".repeat(16);
const THREAD = { id: TID, assistant: "uat", name: "q", name_source: "first-message", project: "Unsorted",
  project_source: "unsorted", parent: null, updated: 2, created: 1, turn_count: 1 };
const calls = [], reads = [];
global.fetch = async (url, opts) => {
  calls.push(url);
  let body = { mode: "console", backend: "fixture", default: "uat", assistants: [{ id: "uat", name: "uat", instructions: "", answering: 0 }] };
  if (/chat\/turn$/.test(url)) body = { turn_id: "T2", attachments: [], thread: THREAD };
  else if (/chat\/cancel\/T1$/.test(url)) body = { turn_id: "T1", state: "cancelling" };
  else if (url.endsWith("/threads/" + TID)) {
    reads.push(Date.now());
    const state = reads.length <= 3 ? "open" : LATER;
    body = { ...THREAD, turns: [{ turn_id: "T1", text: "q", attachments: [], state, reply: "partial text", result: "partial text" }] };
  } else if (url.startsWith("/api/threads")) body = { threads: [THREAD], assistants: ["uat"], projects: [] };
  else if (url === "/api/docs/roots") body = { roots: [] };
  return { ok: true, status: 200, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 30));
const $ = (id) => document.getElementById(id);
const out = {};
(async () => {
  new Function(code)();
  for (let i = 0; i < 20 && !sources.some((s) => /stream\/T1$/.test(s.url)); i++) await tick();
  out.resumed = { stop_hidden: $("stop-btn").hidden, send: $("send").disabled };
  await sources.find((s) => /stream\/T1$/.test(s.url)).drop();
  await tick();
  $("stop-btn").onclick(); $("stop-btn").onclick(); await tick();
  out.first_tick_reads = reads.length - 1;
  const end = Date.now() + 8000;
  while (!$("stop-btn").hidden && Date.now() < end) await tick();
  const evs = $("events").children.flatMap((t) => t.children);
  const gaps = [reads[2] - reads[1], reads[3] - reads[2]]; // the re-reads up to the settling one
  out.after = { stop_hidden: $("stop-btn").hidden, send: $("send").disabled, conn: $("conn").textContent,
    text: evs.map((e) => e.textContent).join("|"), min_gap: Math.min(...gaps),
    cancel: calls.filter((u) => /chat\/cancel\/T1$/.test(u)).length };
  $("text").value = "next"; $("compose").onsubmit({ preventDefault() {} }); await tick();
  out.posted = calls.filter((u) => /chat\/turn$/.test(u)).length;
  console.log(JSON.stringify(out));
  process.exit(0);
})().catch((e) => { console.error(e); process.exit(1); });
"""


def run_resumed(later: str) -> dict[str, Any]:
    """Run ``RESUMED`` under Node with the thread read's final state ``later``; answer the harness record."""
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(RESUMED.replace("__LATER__", json.dumps(later)), encoding="utf-8")
        run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60, check=False)
    assert run.returncode == 0, run.stderr
    got: dict[str, Any] = json.loads(run.stdout.strip().splitlines()[-1])
    return got


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ResumedStopTests(unittest.TestCase):
    def test_stop_after_a_resumed_stream_error_runs_one_re_read_loop_and_settles_once(self) -> None:
        got = run_resumed("interrupted")
        self.assertEqual(got["resumed"], {"stop_hidden": False, "send": True})
        after = got["after"]
        self.assertEqual(got["first_tick_reads"], 1, "two re-read loops ran for one turn")
        self.assertGreaterEqual(after["min_gap"], 900, "two thread reads within one tick")
        self.assertEqual((after["stop_hidden"], after["send"], after["conn"], after["cancel"]), (True, False, "idle", 1))
        self.assertIn("Interrupted:", after["text"])
        self.assertEqual(got["posted"], 1, "the composer did not post a new turn after the settle")

    def test_an_unknown_saved_state_is_not_confirmed_and_never_shown_interrupted(self) -> None:
        got = run_resumed("paused")
        after = got["after"]
        self.assertNotIn("Interrupted", after["text"])
        self.assertIn("Not confirmed: its saved state is \"paused\"", after["text"])
        self.assertEqual((after["stop_hidden"], after["send"], after["conn"]), (True, False, "idle"))
        self.assertEqual(got["posted"], 1)


if __name__ == "__main__":
    unittest.main(verbosity=2)
