// #12983: the Cancel button in real Chromium with the shipped extension.
// Why: the fake-Chrome tests cannot show what Chromium hit-tests under the button, which nodes a modal dialog makes
//   inert, whether a page's policy unstyles the button, that a page cannot press or read it, that a real press reaches
//   the worker, or that a rule Chrome dropped is gone.
// What: cancel_overlay.html has the policy `default-src 'none'; style-src 'none'` with Trusted Types. The press is a mouse
//   event sent by the harness, not by the extension; each time runs from just before it to the agent's answer. The
//   reads and clicks under the button are lib/cancel_under.mjs. Invented values.
// Not here: a read's forced frame and a tab in the background, since a user cannot press a button they do not see.
// Run: node --test --test-concurrency=1 crates/trusty-browser/tests/extension/test_cancel_live.mjs
// Test: `reads and clicks exactly under the button are the page's, at 100% and 125% zoom and over a dialog`,
//   `neither the page nor its policy can press, read or unstyle the button`,
//   `the user's press ends each kind of work inside 2 s of the press`,
//   `a press works over a dialog, a nested one, one in a closed shadow root, a popover and full screen`,
//   `after the user's press no request of the tab carries the header and its emulation is gone`.
import assert from "node:assert/strict";
import {createServer} from "node:http";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {ASK, BUTTON, underButton} from "./lib/cancel_under.mjs";
import {OPEN, paintedRead, sleep, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/cancel_overlay.html", import.meta.url));
const SEEN_READ = `async ask => ({reply:await (${ASK})(ask)})`;
const FRONT = `async tab => { await chrome.tabs.update(tab, {active:true}); await new Promise(done => setTimeout(done, 500)); }`;
const PAGE = `async ({tab, call, arg}) => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[call, arg ?? null],
  func:async (call, arg) => (await window[call](arg)) ?? null}))[0].result`;
const BLOCKED = "tab => TrustyCancel.blocked(tab)";
// Stands in for the native port, whose loss would end the cancelled state in the middle of a test.
const PRELUDE = `{
  const event = {addListener() {}};
  chrome.identity.getProfileUserInfo = async () => ({email:"qa@example.org"});
  chrome.runtime.connectNative = () => ({onMessage:event, onDisconnect:event, postMessage() {}, disconnect() {}});
}`;
const capture = (tab, document) => ({op:"page_capture_network", tab, document, window_ms:20000, until:"window",
  include_bodies:false, url_filter:null, max_body_bytes:1000, reload:false});

// A tab at `url` in front, read once, so that its banner stands. Returns its id and document.
async function worked(run, url) {
  const {tab} = await run(OPEN, url);
  await run(FRONT, tab);
  return {tab, document:await read(run, tab)};
}
async function read(run, tab) {
  const ask = {op:"page_read", tab, document:null, scope_ref:null, max_chars:50000, viewport_only:false, include_text:true};
  const {seen, all} = await paintedRead(run, SEEN_READ, ask);
  assert.equal(seen.reply.ok, true, all);
  return seen.reply.result.document;
}
// The button once a press can reach it; fails after 1 s, four looks of the content script.
async function button(run, tab, what) {
  let at;
  for (let i = 0; i < 10; i++) {
    at = await run(BUTTON, tab);
    if (at?.onTop) return at;
    await sleep(100);
  }
  assert.fail(`${what}: no press can reach the button: ${JSON.stringify(at)}`);
}
// The user presses Cancel at `url` while `ask` runs; `ask` must end as cancelled within 2 s of the press.
async function cancelled(t, {run, press}, {ask, tab, url, delay = 1500, what, before = async () => {}}) {
  let ended = null;
  const work = run(ASK, ask).then(reply => { ended = Date.now(); return reply; });
  await sleep(delay);
  await before();
  const at = await button(run, tab, what);
  assert.equal(ended, null, `${what}: the work ended by itself`);
  const began = Date.now();
  await press(url, at);
  const reply = await work, took = ended - began;
  assert.deepEqual([reply.error, reply.reason], ["OutcomeUnknown", "user_cancelled"], `${what}: ${JSON.stringify(reply)}`);
  assert.ok(took < 2000, `${what}: the answer took ${took} ms`);
  t.diagnostic(`${what}: the answer took ${took} ms from the press`);
  return at;
}
// The tab is refused, the first browser_select too; the second one gives it back.
async function handBack(run, tab) {
  for (const op of ["page_reload", "page_tab"]) assert.equal((await run(ASK, {op, tab})).error, "UserCancelled", op);
  assert.equal((await run(ASK, {op:"page_tab", tab})).ok, true);
}

test("reads and clicks exactly under the button are the page's, at 100% and 125% zoom and over a dialog", {timeout:180000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    for (const [zoom, kind] of [[1, null], [1.25, null], [1, "dialog"], [1, "nested"]]) {
      const {tab, document} = await worked(run, `${url}?${zoom}${kind}`);
      await run("([tab, zoom]) => chrome.tabs.setZoom(tab, zoom)", [tab, zoom]);
      if (kind) await run(PAGE, {tab, call:"cover", arg:kind});
      const {home} = await button(run, tab, `${zoom} ${kind}`);
      assert.equal(home, {dialog:"outer", nested:"inner"}[kind] ?? "html");
      await underButton({run, tab, document, zoom});
      await run("([tab, zoom]) => chrome.tabs.setZoom(tab, zoom)", [tab, 1]);
      t.diagnostic(`zoom ${zoom}, ${kind ?? "the bare page"}: the same with and without the marks`);
    }
  }, {prelude:PRELUDE}));

test("neither the page nor its policy can press, read or unstyle the button", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const {tab} = await worked(run, url);
    const at = await button(run, tab, "the bare page");
    assert.deepEqual([at.pointer, at.background], ["auto", "rgb(255, 255, 255)"], JSON.stringify(at));
    assert.ok(at.width > 30, "the page's policy unstyled the button");
    const attack = await run(PAGE, {tab, call:"attack"});
    assert.deepEqual([attack.host, attack.wide, attack.root, attack.text, attack.sent, attack.found, attack.focused, attack.overlay],
      ["div", true, null, "", false, false, false, "undefined"], JSON.stringify(attack));
    assert.doesNotMatch(attack.selected, /Cancel|agent is working/);
    assert.equal(await run(BLOCKED, tab), false, "the page pressed Cancel");
  }, {prelude:PRELUDE}));

test("the user's press ends each kind of work inside 2 s of the press", {timeout:120000}, async t => {
  // A server that never answers /slow, so the navigation to it has not committed when the user presses.
  let slow = null;
  const server = createServer((req, res) => {
    if (req.url === "/slow") { slow = {closed:false}; res.on("close", () => { slow.closed = true; }); return; }
    res.writeHead(200, {"Content-Type":"text/html"});
    res.end("<title>page</title><body><p style='height:4000px'>ready");
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${server.address().port}`;
  try {
    await withChromium(t, FIXTURE, async browser => {
      const {run} = browser, other = await run(OPEN, origin + "/other");
      const kinds = {
        "a network capture":(tab, document) => capture(tab, document),
        "a scroll":(tab, document) => ({op:"page_scroll", tab, document, to:"down", ref:null, wait_ms:5000}),
        "a navigation not committed":tab => ({op:"page_navigate", tab, url:origin + "/slow"}),
      };
      for (const [what, ask] of Object.entries(kinds)) {
        const url = `${origin}/${encodeURIComponent(what)}`, {tab, document} = await worked(run, url);
        await cancelled(t, browser, {ask:ask(tab, document), tab, url, what});
        if (what.startsWith("a navigation")) {
          for (let i = 0; i < 40 && !slow.closed; i++) await sleep(50);
          assert.equal(slow?.closed, true, "the load goes on 2 s after the press");
        }
        await handBack(run, tab);
        assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true, what);
        assert.equal((await run(ASK, {op:"page_reload", tab:other.tab})).ok, true, "another tab was hit");
      }
    }, {prelude:PRELUDE});
  } finally { server.closeAllConnections(); server.close(); }
});

test("a press works over a dialog, a nested one, one in a closed shadow root, a popover and full screen", {timeout:180000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run, press, url} = browser;
    const homes = {dialog:"outer", nested:"inner", shadow:"hidden", popover:"html", fullscreen:"html"};
    for (const [kind, home] of Object.entries(homes)) {
      const page = `${url}?${kind}`, {tab, document} = await worked(run, page);
      // Opened after the banner, while the work runs.
      const open = async () => {
        if (kind !== "fullscreen") return run(PAGE, {tab, call:"cover", arg:kind});
        await press(page, {x:30, y:305}); // Chrome wants a user's click for full screen.
        await sleep(500);
        const [on] = await run(`tab => chrome.scripting.executeScript({target:{tabId:tab}, func:() => document.fullscreenElement?.id})`, tab);
        assert.equal(on.result, "stage", "no full screen");
      };
      const at = await cancelled(t, browser, {ask:capture(tab, document), tab, url:page, what:kind, before:open});
      assert.equal(at.home, home, kind);
      await handBack(run, tab);
      // Drawn anew while it is open, and back in the page once the page takes it away.
      await read(run, tab);
      assert.equal((await button(run, tab, kind + ", drawn anew")).home, home);
      await run(PAGE, {tab, call:"uncover"});
      assert.equal((await button(run, tab, kind + ", taken away")).home, "html");
      assert.equal(await run(BLOCKED, tab), false);
    }
  }, {prelude:PRELUDE}));

const NAME = "x-preview-invented", VALUE = "invented value 12983";
const FETCH = `async tabId => (await chrome.scripting.executeScript({target:{tabId}, world:"MAIN",
  func:async () => (await fetch("/data", {cache:"no-store"})).text()}))[0].result`;
const LEFT = `async tab => ({rules:(await chrome.declarativeNetRequest.getSessionRules()).filter(r => r.condition.tabIds.includes(tab)).length,
  attached:(await chrome.debugger.getTargets()).some(target => target.tabId === tab && target.attached),
  dark:(await chrome.scripting.executeScript({target:{tabId:tab}, func:() => matchMedia("(prefers-color-scheme: dark)").matches}))[0].result})`;

test("after the user's press no request of the tab carries the header and its emulation is gone", {timeout:120000}, async t => {
  const server = createServer((req, res) => {
    res.writeHead(200, {"Content-Type":req.url === "/data" ? "text/plain" : "text/html", "Cache-Control":"no-store"});
    res.end(req.url === "/data" ? req.headers[NAME] ?? "none" : "<title>page</title>ready");
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${server.address().port}`;
  try {
    await withChromium(t, FIXTURE, async browser => {
      const {run} = browser, url = origin + "/page", {tab, document} = await worked(run, url), other = await run(OPEN, origin + "/other");
      const dark = {javascript:true, color_scheme:"dark", width:0, height:0};
      const set = at => run(ASK, {op:"page_headers", tab:at, origin, headers:[{name:NAME, value:VALUE}]});
      for (const at of [tab, other.tab]) {
        const done = await set(at);
        assert.deepEqual(done.result, {active:1}, JSON.stringify(done));
      }
      assert.equal((await run(ASK, {op:"page_emulate", tab, ...dark})).ok, true);
      assert.equal(await run(FETCH, tab), VALUE);
      const before = await run(LEFT, tab);
      assert.ok(before.rules > 0 && before.attached && before.dark, JSON.stringify(before));
      await cancelled(t, browser, {ask:capture(tab, document), tab, url, what:"a capture with headers and emulation"});
      let left;
      for (let i = 0; i < 40; i++) {
        left = await run(LEFT, tab);
        if (!left.rules && !left.attached && !left.dark) break;
        await sleep(50);
      }
      assert.deepEqual(left, {rules:0, attached:false, dark:false}, "left 2 s after the answer");
      assert.equal(await run(FETCH, tab), "none");
      assert.equal(await run(FETCH, other.tab), VALUE, "the other tab lost its header");
      await handBack(run, tab);
      assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true);
      assert.equal(await run(FETCH, tab), "none");
    }, {prelude:PRELUDE});
  } finally { server.close(); }
});
