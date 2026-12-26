// #14102: page_headers in real Chromium with the shipped extension.
// Why: the fake Chrome of test_headers.mjs only claims what a session rule and a service-worker bypass do.
// What: a loopback server answers `/data` with the header it received. A page there registers a service worker that
//   answers `/data` itself, so the server's answer proves the bypass. The worker sets the header, the tab loads and
//   fetches, then an emulation reset, a network capture and a page_read of the tab, which is hidden, run; a second
//   tab never carries it, and a clear ends it: no request of any page carries it from then on.
//   Then a new set is in force when the worker is stopped: the next worker finds its two rules and removes them
//   before it asks for the native port, and a load carries nothing. The mark it kept of that set goes with the first
//   page op. Two facts the marks rest on (#14102 N1): Chrome answers a removal after a set asked for before it, and
//   names a closed tab `No tab with id`. PRELUDE stands in for the port and the signed-in
//   account and logs the order. Not here: the end of a grant, session or tab; a redirect or a
//   foreign frame is in test_headers_sites_live.mjs. Invented value.
// Run: node --test crates/trusty-browser/tests/extension/test_headers_live.mjs
// Test: `the header reaches one tab through a service worker until it is cleared or the worker restarts`.
import assert from "node:assert/strict";
import {createServer} from "node:http";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, paintedRead, sleep, withChromium} from "./lib/chromium.mjs";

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
// A page_read of a tab, with what it read under: the tab hidden, and the headers' use of the debugger attachment.
const READ = `async tab => {
  const holds = TrustyEmulation.headers(tab);
  const [seen] = await chrome.scripting.executeScript({target:{tabId:tab}, func:() => document.visibilityState});
  const reply = await (${ASK})({op:"page_read", tab, document:null, scope_ref:null, max_chars:50000, viewport_only:false,
    include_text:true});
  return {reply, holds, visibility:seen.result};
}`;
// Runs before worker.js in every worker: what it found, and whether a removal had finished when it connected.
const PRELUDE = `{
  const dnr = chrome.declarativeNetRequest, update = dnr.updateSessionRules.bind(dnr);
  const count = async () => (await dnr.getSessionRules()).length;
  const log = globalThis.__log = {order:[], found:count(), standing:null};
  dnr.updateSessionRules = async change => { await update(change); log.order.push(change.addRules ? "set" : "removed"); };
  chrome.identity.getProfileUserInfo = async () => ({email:"qa@example.org"});
  const event = {addListener() {}};
  chrome.runtime.connectNative = name => {
    if (name === "com.trusty.browser") { log.order.push("connect"); log.standing ??= count(); }
    return {onMessage:event, onDisconnect:event, postMessage() {}, disconnect() {}};
  };
}`;
const RESTARTED = `async () => {
  for (let i = 0; i < 100 && !__log.order.includes("connect"); i++) await new Promise(done => setTimeout(done, 100));
  return {old:typeof __qa, found:await __log.found, order:__log.order.slice(0, 2), standing:await __log.standing};
}`;
const ORDER = `async tabId => {
  const dnr = chrome.declarativeNetRequest, answers = [];
  const rule = id => ({id, action:{type:"block"}, condition:{tabIds:[tabId], regexFilter:"^https://never\\\\.example/" + id}});
  const ids = Array.from({length:500}, (_, i) => 100000 + i);
  await Promise.all([dnr.updateSessionRules({addRules:ids.map(rule)}).then(() => answers.push("set")),
    dnr.updateSessionRules({removeRuleIds:ids}).then(() => answers.push("removed"))]);
  return {answers, left:(await dnr.getSessionRules()).length,
    closed:await chrome.tabs.get(987654321).catch(error => error.message)};
}`;
const FREED = `async tab => {
  const kept = async () => (await chrome.storage.local.get("header_tabs")).header_tabs;
  const before = await kept();
  await TrustyHeaders.free(tab);
  return {before:Object.keys(before), after:await kept()};
}`;
const DOCUMENT = `async tabId => (await chrome.scripting.executeScript({target:{tabId}, func:() => 0}))[0].documentId`;

test("the header reaches one tab through a service worker until it is cleared or the worker restarts", {timeout:120000}, async t => {
  const loads = [], sent = [];
  const server = createServer((req, res) => {
    const got = req.headers[NAME] ?? "none";
    const [type, body] = req.url === "/sw.js" ? ["text/javascript", SERVICE_WORKER]
      : req.url === "/data" ? ["text/plain", got] : ["text/html", "<title>page</title>ready"];
    sent.push(got);
    if (req.url.startsWith("/page")) loads.push(got);
    res.writeHead(200, {"Content-Type":type, "Cache-Control":"no-store"});
    res.end(body);
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${server.address().port}`;
  try {
    await withChromium(t, FIXTURE, async ({run, restartWorker}) => {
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
      // #12440: a hidden tab's read forces a frame through the debugger, on the attachment the headers hold.
      const {replies, all} = await paintedRead(async (script, arg) => {
        const seen = await run(script, arg);
        assert.deepEqual([seen.holds, seen.visibility], [true, "hidden"], "the read proves nothing about a held, hidden tab");
        return seen;
      }, READ, tab);
      for (const {ok, error, reason, result} of replies) {
        if (ok) assert.match(result.text, /ready/, all);
        else {
          assert.equal(error, "NotPainted", all);
          assert.ok(["debugger_busy", "timed_out", "capture_failed"].includes(reason), all);
        }
      }
      t.diagnostic(`the read of the hidden tab: ${replies.map(r => r.ok ? "content" : r.reason).join(", ")}`);
      assert.equal(await run(DATA, tab), VALUE, "after a read of the hidden tab");
      const loaded = loads.length;
      assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true);
      assert.deepEqual(loads.slice(loaded), [VALUE], "a load after a read of the hidden tab");
      assert.deepEqual((await run(ASK, {op:"page_headers", tab, origin:null, headers:[]})).result, {active:0});
      const cleared = sent.length;
      await run(ASK, {op:"page_reload", tab});
      assert.equal(loads.at(-1), "none");
      assert.deepEqual(await run("() => chrome.declarativeNetRequest.getSessionRules()"), []);
      assert.notEqual(await run(DATA, tab), VALUE, "a fetch after the clear");
      assert.ok(sent.length > cleared, "no request reached the server after the clear");
      assert.deepEqual(sent.slice(cleared).filter(got => got !== "none"), [], "a request after the clear");
      const order = await run(ORDER, tab);
      assert.deepEqual([order.answers, order.left], [["set", "removed"], 0], "a removal overtook the set before it");
      assert.match(order.closed, /^No tab with id/);
      // #14102 R3. The pairing comes last: with it the first worker could connect, and a lost port ends the headers.
      const again = await run(ASK, {op:"page_headers", tab, origin, headers:[{name:NAME, value:VALUE}]});
      assert.deepEqual(again.result, {active:1}, JSON.stringify(again));
      assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true);
      assert.equal(loads.at(-1), VALUE);
      assert.equal((await run("() => chrome.declarativeNetRequest.getSessionRules()")).length, 2);
      await run(`pairing => chrome.storage.local.set({pairing})`, {profile:"p", email:"qa@example.org", key:"a".repeat(64)});
      const next = await restartWorker();
      assert.deepEqual(await next(RESTARTED), {old:"undefined", found:2, order:["removed", "connect"], standing:0});
      assert.deepEqual(await next(FREED, tab), {before:[String(tab)], after:{}});
      const before = loads.length;
      await next("tab => chrome.tabs.reload(tab)", tab);
      for (let i = 0; i < 100 && loads.length === before; i++) await sleep(100);
      assert.deepEqual(loads.slice(before), ["none"], "a load after the restart");
    }, {prelude:PRELUDE});
  } finally { server.close(); }
});
