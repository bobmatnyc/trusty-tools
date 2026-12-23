// #14102: page_headers in real Chromium with the shipped extension.
// Why: the fake Chrome of test_headers.mjs only claims what a session rule and a service-worker bypass do.
// What: a loopback server answers `/data` with the header it received. A page there registers a service worker that
//   answers `/data` itself, so the server's answer proves the bypass. The worker sets the header, the tab loads and
//   fetches, then an emulation reset and a network capture run; a second tab never carries it, and a clear and a
//   worker sweep end it. Invented value.
// Run: node --test crates/trusty-browser/tests/extension/test_headers_live.mjs
// Test: `the header reaches one tab through a service worker until it is cleared`.
import assert from "node:assert/strict";
import {createServer} from "node:http";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/streamed_fallback.html", import.meta.url));
const NAME = "x-preview-invented", VALUE = "invented value 14102";
const SERVICE_WORKER = `self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", e => e.waitUntil(self.clients.claim()));
self.addEventListener("fetch", e => {
  if (new URL(e.request.url).pathname === "/data") e.respondWith(new Response("from the service worker"));
});`;
const ASK = `async req => {
  const ask = {id:1, email:"qa@example.org", grant:"g", ...req};
  try { return await __qa.command(ask); } catch (error) { return __qa.failure(ask, error); }
}`;
const REGISTER = `async tabId => {
  await chrome.scripting.executeScript({target:{tabId}, world:"MAIN", func:async () => {
    await navigator.serviceWorker.register("/sw.js");
    await navigator.serviceWorker.ready;
    while (!navigator.serviceWorker.controller) await new Promise(done => setTimeout(done, 20));
  }});
}`;
const DATA = `async tabId => (await chrome.scripting.executeScript({target:{tabId}, world:"MAIN",
  func:async () => (await fetch("/data", {cache:"no-store"})).text()}))[0].result`;
const DOCUMENT = `async tabId => (await chrome.scripting.executeScript({target:{tabId}, func:() => 0}))[0].documentId`;

test("the header reaches one tab through a service worker until it is cleared", {timeout:90000}, async t => {
  const loads = [];
  const server = createServer((req, res) => {
    const got = req.headers[NAME] ?? "none";
    const [type, body] = req.url === "/sw.js" ? ["text/javascript", SERVICE_WORKER]
      : req.url === "/data" ? ["text/plain", got] : ["text/html", "<title>page</title>ready"];
    if (req.url.startsWith("/page")) loads.push(got);
    res.writeHead(200, {"Content-Type":type, "Cache-Control":"no-store"});
    res.end(body);
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${server.address().port}`;
  try {
    await withChromium(t, FIXTURE, async ({run}) => {
      const {tab} = await run(OPEN, origin + "/page"), second = await run(OPEN, origin + "/page?second");
      await run(REGISTER, tab);
      assert.equal(await run(DATA, tab), "from the service worker", "the harness has no service worker to bypass");
      const set = await run(ASK, {op:"page_headers", tab, origin, headers:[{name:NAME, value:VALUE}]});
      assert.deepEqual(set.result, {active:1}, JSON.stringify(set));
      assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true);
      assert.equal(loads.at(-1), VALUE);
      assert.equal(await run(DATA, tab), VALUE);
      assert.equal(await run(DATA, second.tab), "from the service worker", "the second tab lost its service worker");
      const emulate = {op:"page_emulate", tab, javascript:true, color_scheme:"dark", width:0, height:0};
      assert.equal((await run(ASK, emulate)).ok, true);
      assert.equal((await run(ASK, {...emulate, color_scheme:null})).ok, true);
      assert.equal(await run(DATA, tab), VALUE, "after an emulation reset");
      const capture = await run(ASK, {op:"page_capture_network", tab, document:await run(DOCUMENT, tab), window_ms:300,
        until:"window", include_bodies:false, url_filter:null, max_body_bytes:1000, reload:false});
      assert.equal(capture.ok, true, JSON.stringify(capture));
      assert.equal(await run(DATA, tab), VALUE, "after a capture");
      assert.deepEqual((await run(ASK, {op:"page_headers", tab, origin:null, headers:[]})).result, {active:0});
      await run(ASK, {op:"page_reload", tab});
      assert.equal(loads.at(-1), "none");
      assert.deepEqual(await run("() => chrome.declarativeNetRequest.getSessionRules()"), []);
    });
  } finally { server.close(); }
});
