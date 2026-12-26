// #12983: the Cancel button in real Chromium with the shipped extension.
// Why: the fake-Chrome tests cannot show what Chromium hit-tests under the button, whether a page's policy unstyles it,
//   that a page cannot press or read it, that a real press reaches the worker, or that a rule Chrome dropped is gone.
// What: cancel_overlay.html has the policy `default-src 'none'; style-src 'none'` with Trusted Types, and a button that
//   fills the strip under the banner. The read, the find and the agent's click are the same with and without the marks;
//   the page tries to press and to read the button; a trusted press ends a network capture inside 2 s and blocks the
//   tab until page_tab. In the second test the press removes a real session rule, and a request after it carries
//   nothing. Invented value.
// Run: node --test --test-concurrency=1 crates/trusty-browser/tests/extension/test_cancel_live.mjs
// Test: `the user's press ends the work and neither the page nor the agent can press`,
//   `after the user's press no request of the tab carries the header`.
import assert from "node:assert/strict";
import {createServer} from "node:http";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, paintedRead, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/cancel_overlay.html", import.meta.url));
const ASK = `async req => {
  const ask = {id:1, email:"qa@example.org", grant:"g", ...req};
  try { return await __qa.command(ask); } catch (error) { return __qa.failure(ask, error); }
}`;
const SEEN = `async ask => ({reply:await (${ASK})(ask)})`;
// Turns the marks off (true) and on; the tab's own are taken away.
const HIDE = `async off => {
  globalThis.__working ??= TrustyControlIndicator.working;
  TrustyControlIndicator.working = off ? async () => {} : __working;
  if (off) await TrustyControlIndicator.clearAll();
}`;
const CLICKS = `async tab => JSON.parse((await chrome.scripting.executeScript({target:{tabId:tab},
  func:() => document.body.dataset.clicks || "[]"}))[0].result)`;
const ATTACK = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", func:() => attack()}))[0].result`;
// The button's box and style, which only the extension's world can reach.
const BUTTON = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
  const button = chrome.dom.openOrClosedShadowRoot(globalThis.trustyOverlay).querySelector("button");
  const box = button.getBoundingClientRect(), css = getComputedStyle(button);
  return {x:box.left + box.width / 2, y:box.top + box.height / 2, width:box.width, pointer:css.pointerEvents,
    background:css.backgroundColor, onTop:document.elementFromPoint(box.left + 5, box.top + 5) === globalThis.trustyOverlay};
}}))[0].result`;
// Starts `ask`, presses the button as the user after `delay` ms, and answers how long the reply then took.
//   CDP input is trusted, as a mouse is. The running command may hold the debugger; Chrome shares it with us.
const PRESS = `async ({ask, tab, at, delay}) => {
  const work = ask ? (${ASK})(ask) : null;
  await new Promise(done => setTimeout(done, delay));
  const own = await chrome.debugger.attach({tabId:tab}, "1.3").then(() => true, () => false);
  let pressed;
  const blocked = (async () => { while (!TrustyCancel.blocked(tab)) await new Promise(done => setTimeout(done, 5)); pressed ??= Date.now(); })();
  for (const type of ["mousePressed", "mouseReleased"]) {
    await chrome.debugger.sendCommand({tabId:tab}, "Input.dispatchMouseEvent",
      {type, x:at.x, y:at.y, button:"left", clickCount:1}).catch(() => {});
  }
  await Promise.race([blocked, new Promise((_, no) => setTimeout(() => no(new Error("the press never arrived")), 10000))]);
  const reply = await work, took = Date.now() - pressed;
  if (own) await chrome.debugger.detach({tabId:tab}).catch(() => {});
  return {reply, took};
}`;
const FRONT = `async tab => { await chrome.tabs.update(tab, {active:true}); await new Promise(done => setTimeout(done, 500)); }`;
// Stands in for the native port, whose loss would end the cancelled state in the middle of a test.
const PRELUDE = `{
  const event = {addListener() {}};
  chrome.identity.getProfileUserInfo = async () => ({email:"qa@example.org"});
  chrome.runtime.connectNative = () => ({onMessage:event, onDisconnect:event, postMessage() {}, disconnect() {}});
}`;
const capture = (tab, document) => ({op:"page_capture_network", tab, document, window_ms:20000, until:"window",
  include_bodies:false, url_filter:null, max_body_bytes:1000, reload:false});

test("the user's press ends the work and neither the page nor the agent can press", {timeout:120000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const {tab} = await run(OPEN, url), other = await run(OPEN, url);
    await run(FRONT, tab);
    const read = {op:"page_read", tab, document:null, scope_ref:null, max_chars:50000, viewport_only:false, include_text:true};
    const answers = [];
    let document, ref;
    for (const off of [true, false]) {
      await run(HIDE, off);
      const {seen, all} = await paintedRead(run, SEEN, read);
      assert.equal(seen.reply.ok, true, all);
      document = seen.reply.result.document;
      ref = seen.reply.result.elements.find(e => e.name === "Under the banner").ref;
      const found = await run(ASK, {op:"page_find", tab, document, role:"button", name:null, text:null, within_ref:null, limit:5});
      const click = await run(ASK, {op:"page_click", tab, document, ref, dialog:"dismiss"});
      answers.push(JSON.parse(JSON.stringify({read:seen.reply.result, found:found.result, click})));
    }
    // A click changes nothing a read reports, so the answers are equal to the last field.
    assert.equal(answers[0].click.ok, true, JSON.stringify(answers[0].click));
    assert.deepEqual(answers[1], answers[0]);
    assert.deepEqual(await run(CLICKS, tab), [true, true], "a click did not reach the page under the banner");
    assert.equal(await run("tab => TrustyCancel.blocked(tab)", tab), false, "the agent's click pressed Cancel");

    const before = await run(BUTTON, tab);
    assert.deepEqual([before.pointer, before.background, before.onTop], ["auto", "rgb(255, 255, 255)", true], JSON.stringify(before));
    assert.ok(before.width > 30, "the page's policy unstyled the button");
    const attack = await run(ATTACK, tab);
    assert.deepEqual([attack.host, attack.wide, attack.root, attack.text, attack.sent, attack.found, attack.focused, attack.overlay],
      ["div", true, null, "", false, false, false, "undefined"], JSON.stringify(attack));
    assert.doesNotMatch(attack.selected, /Cancel|agent is working/);
    assert.equal(await run("tab => TrustyCancel.blocked(tab)", tab), false, "the page pressed Cancel");

    const {reply, took} = await run(PRESS, {ask:capture(tab, document), tab, at:await run(BUTTON, tab), delay:3000});
    assert.deepEqual([reply.error, reply.reason], ["OutcomeUnknown", "user_cancelled"], JSON.stringify(reply));
    assert.ok(took < 2000, `the answer took ${took} ms`);
    t.diagnostic(`the answer took ${took} ms after the press`);
    assert.equal((await run(ASK, {op:"page_reload", tab})).error, "UserCancelled");
    assert.equal((await run(ASK, {op:"page_reload", tab:other.tab})).ok, true);
    assert.equal((await run(ASK, {op:"page_tab", tab})).ok, true);
    assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true);
  }, {prelude:PRELUDE}));

const NAME = "x-preview-invented", VALUE = "invented value 12983";
const FETCH = `async tabId => (await chrome.scripting.executeScript({target:{tabId}, world:"MAIN",
  func:async () => (await fetch("/data", {cache:"no-store"})).text()}))[0].result`;

test("after the user's press no request of the tab carries the header", {timeout:120000}, async t => {
  const server = createServer((req, res) => {
    res.writeHead(200, {"Content-Type":req.url === "/data" ? "text/plain" : "text/html", "Cache-Control":"no-store"});
    res.end(req.url === "/data" ? req.headers[NAME] ?? "none" : "<title>page</title>ready");
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${server.address().port}`;
  try {
    await withChromium(t, FIXTURE, async ({run}) => {
      const {tab} = await run(OPEN, origin + "/page");
      await run(FRONT, tab);
      const set = await run(ASK, {op:"page_headers", tab, origin, headers:[{name:NAME, value:VALUE}]});
      assert.deepEqual(set.result, {active:1}, JSON.stringify(set));
      assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true);
      assert.equal(await run(FETCH, tab), VALUE);
      await run(PRESS, {tab, at:await run(BUTTON, tab), delay:500});
      const left = `async () => {
        for (let i = 0; i < 40 && (await chrome.declarativeNetRequest.getSessionRules()).length; i++) await new Promise(d => setTimeout(d, 50));
        return (await chrome.declarativeNetRequest.getSessionRules()).length;
      }`;
      assert.equal(await run(left), 0, "a rule is left 2 s after the press");
      assert.equal(await run(FETCH, tab), "none");
      assert.equal((await run(ASK, {op:"page_tab", tab})).ok, true);
      assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true);
      assert.equal(await run(FETCH, tab), "none");
    }, {prelude:PRELUDE});
  } finally { server.close(); }
});
