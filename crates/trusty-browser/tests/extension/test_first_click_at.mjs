// #14448: page_click_at directly after the first page_screenshot, against real Chromium.
// Why: Chrome shows its debugging bar after the attach, which makes the page lower for about 150 ms. A screenshot
//   that read the size at once was already out of date when its click came, so the click was refused StaleCapture.
//   Fake-Chrome tests set the page's heights themselves, so they cannot show what the bar does.
// What: opens background_click.html in a foreground tab no debugger was attached to, takes the first screenshot and
//   clicks the button at once: the click must be accepted and reach the page. Then the window gets lower for real:
//   the same capture must be refused StaleCapture with no click, and a new screenshot's click is accepted again.
//   The page heights are printed: with no difference between the first two, this host showed no bar, and the
//   first click then does not prove the fix.
// Run: node --test crates/trusty-browser/tests/extension/test_first_click_at.mjs
// Test: `the first click after the first screenshot is accepted and a resized page is refused`.
import assert from "node:assert/strict";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/background_click.html", import.meta.url));

// A screenshot (unless `metrics` of an earlier one are given) and at once a click at `at`, in one worker call, so
// no round trip of the harness gives the page time to settle.
const SHOOT_AND_CLICK = `async ({tab, document, at, metrics}) => {
  const ask = async fields => {
    const req = {id:1, email:"qa@example.org", grant:"g", tab, document, ...fields};
    try { return await __qa.command(req); } catch (error) { return __qa.failure(req, error); }
  };
  if (!metrics) {
    const shot = await ask({op:"page_screenshot"});
    if (!shot.ok) return {shot};
    metrics = shot.result.metrics;
  }
  return {metrics, click:await ask({op:"page_click_at", ...at, metrics, dialog:"dismiss"})};
}`;
const SEEN = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
  const box = document.getElementById("button").getBoundingClientRect();
  return {height:innerHeight, visibility:document.visibilityState, clicks:JSON.parse(document.body.dataset.clicks || "[]"),
    at:{x:box.left + box.width / 2, y:box.top + box.height / 2}};
}})).map(hit => ({...hit.result, document:hit.documentId}))[0]`;
// Makes the tab's window 120 px lower and waits, at most 5 s, until the page is lower too and keeps its height.
const LOWER = `async tab => {
  const height = async () => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => innerHeight}))[0].result;
  const win = await chrome.windows.get((await chrome.tabs.get(tab)).windowId), from = await height();
  await chrome.windows.update(win.id, {height:win.height - 120});
  let last = from, held = 0;
  for (let i = 0; i < 50 && held < 4; i++) {
    await new Promise(done => setTimeout(done, 100));
    const now = await height();
    held = now === last && now < from ? held + 1 : 0;
    last = now;
  }
  return {from, to:last, held};
}`;

test("the first click after the first screenshot is accepted and a resized page is refused", {timeout:90000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const {tab} = await run(OPEN, url);
    await run("async tab => { await chrome.tabs.update(tab, {active:true}); await new Promise(done => setTimeout(done, 500)); }", tab);
    const {document, at, height, visibility} = await run(SEEN, tab);
    assert.equal(visibility, "visible", "the harness could not show the tab");

    const first = await run(SHOOT_AND_CLICK, {tab, document, at});
    assert.ok(first.click, JSON.stringify(first));
    t.diagnostic(`page height ${height} before the attach, ${first.metrics.css_height} in the screenshot`);
    assert.equal(first.click.ok, true, JSON.stringify(first));
    const clicked = [{id:"button", trusted:true}];
    assert.deepEqual((await run(SEEN, tab)).clicks, clicked, "the first click did not reach the page");

    const lower = await run(LOWER, tab);
    assert.equal(lower.held, 4, `the harness could not make the page lower: ${JSON.stringify(lower)}`);
    const stale = await run(SHOOT_AND_CLICK, {tab, document, at, metrics:first.metrics});
    assert.equal(stale.click.error, "StaleCapture", JSON.stringify(stale));
    assert.deepEqual((await run(SEEN, tab)).clicks, clicked, "a refused click reached the page");

    const again = await run(SHOOT_AND_CLICK, {tab, document, at});
    assert.equal(again.click?.ok, true, JSON.stringify(again));
  }));
