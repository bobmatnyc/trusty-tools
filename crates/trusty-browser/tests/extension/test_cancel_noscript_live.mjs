// #12983: the user's press on Cancel in a tab whose JavaScript page_emulate turned off, in real Chromium.
// Why: Chrome's switch acts on the whole page. Whether it also holds back the click handler, the messages and the timer
//   of the extension's own content script is not documented, and the fake Chrome cannot show it.
// What: scripts go off after the banner was drawn, or before the document it is drawn in was loaded. Each case first
//   shows that the page's own scripts are off, then presses while a capture runs: the answer must come within 2 s of
//   the press, and after it the page's scripts work again.
// Run: node --test --test-concurrency=1 crates/trusty-browser/tests/extension/test_cancel_noscript_live.mjs
// Test: `a press works when JavaScript was turned off after the banner was drawn`,
//   `a press works when JavaScript was off before the banner was drawn`.
import assert from "node:assert/strict";
import test from "node:test";
import {FIXTURE, PRELUDE, button, cancelled, capture, handBack, line, read, worked} from "./lib/cancel_live.mjs";
import {ASK} from "./lib/cancel_under.mjs";
import {sleep, withChromium} from "./lib/chromium.mjs";

const OFF = {op:"page_emulate", javascript:false, color_scheme:null, width:0, height:0};
// The page's own script places #full, and full screen starts only in its click handler.
const PLACED = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => document.getElementById("full").style.left}))[0].result`;
const FULL = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => document.fullscreenElement !== null}))[0].result`;

async function pressed(t, browser, {tab, document, url}, what) {
  const {run} = browser;
  await button(run, tab, what);
  await cancelled(t, browser, {ask:capture(tab, document), tab, url, what});
  await handBack(run, tab);
  assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true);
  assert.equal(await run(PLACED, tab), "20px", "the page's scripts stay off after the Cancel");
}

test("a press works when JavaScript was turned off after the banner was drawn", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run, press, url} = browser, {tab, document} = await worked(run, url);
    await button(run, tab, "before the switch");
    const off = await run(ASK, {...OFF, tab});
    assert.equal(off.ok, true, JSON.stringify(off));
    await press(url, {x:30, y:305});
    await sleep(500);
    assert.equal(await run(FULL, tab), false, "the page's scripts still run");
    await pressed(t, browser, {tab, document, url}, "scripts off after the banner");
  }, {prelude:PRELUDE}));

test("a press works when JavaScript was off before the banner was drawn", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run} = browser, {tab} = await worked(run, browser.url), url = browser.url + "?next";
    const off = await run(ASK, {...OFF, tab});
    assert.equal(off.ok, true, JSON.stringify(off));
    // A new document, so its banner is injected and drawn with scripts off.
    const moved = await run(ASK, {op:"page_navigate", tab, url});
    assert.equal(moved.ok, true, JSON.stringify(moved));
    const document = await read(run, tab);
    assert.equal(await run(PLACED, tab), "", "the page's scripts still run");
    // Chrome draws no canvas here; the banner must say all the same what it is.
    const {pixels} = await line(browser, tab, url);
    assert.ok(pixels > 300, `the banner's line has ${pixels} white pixels`);
    await pressed(t, browser, {tab, document, url}, "scripts off before the banner");
  }, {prelude:PRELUDE}));
