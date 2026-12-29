// #12983: what the real-Chromium tests of the Cancel button share: a tab the agent worked in, the user's press while an
// op runs, and the way back. Used by test_cancel_live.mjs, test_cancel_noscript_live.mjs, test_cancel_dialogs_live.mjs.
import assert from "node:assert/strict";
import {fileURLToPath} from "node:url";
import {ASK, BUTTON} from "./cancel_under.mjs";
import {OPEN, paintedRead, sleep} from "./chromium.mjs";

export const FIXTURE = fileURLToPath(new URL("../fixtures/cancel_overlay.html", import.meta.url));
const SEEN_READ = `async ask => ({reply:await (${ASK})(ask)})`;
const FRONT = `async tab => { await chrome.tabs.update(tab, {active:true}); await new Promise(done => setTimeout(done, 500)); }`;
// Calls the page's own `call`; an error there is this script's error, since executeScript would answer null for it.
export const PAGE = `async ({tab, call, arg}) => {
  const [{result}] = await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[call, arg ?? null],
    func:async (call, arg) => {
      try { return {value:(await window[call](arg)) ?? null}; } catch (error) { return {error:String(error?.stack || error)}; }
    }});
  if (!result || result.error) throw new Error(call + " failed in the page: " + result?.error);
  return result.value;
}`;
// How many Cancels of the user the worker has acted on in `tab`; the first call starts the count.
const COUNT = `tab => {
  if (!globalThis.__acted) {
    const acted = globalThis.__acted = [], cancel = TrustyCancel.cancel;
    TrustyCancel.cancel = (tab, at) => { const done = cancel(tab, at); if (done) acted.push(tab); return done; };
  }
  return __acted.filter(t => t === tab).length;
}`;
// The page's size as a coordinate action compares it, and the window's height.
const SIZE = `async tab => ({zoom:await chrome.tabs.getZoom(tab), ...(await chrome.scripting.executeScript({target:{tabId:tab},
  func:() => ({css_width:innerWidth, css_height:innerHeight, device_pixel_ratio:devicePixelRatio, scroll_x:scrollX, scroll_y:scrollY, outer:outerHeight})}))[0].result})`;
export const BLOCKED = "tab => TrustyCancel.blocked(tab)";
// Stands in for the native port, whose loss would end the cancelled state in the middle of a test.
export const PRELUDE = `{
  const event = {addListener() {}};
  chrome.identity.getProfileUserInfo = async () => ({email:"qa@example.org"});
  chrome.runtime.connectNative = () => ({onMessage:event, onDisconnect:event, postMessage() {}, disconnect() {}});
}`;
export const capture = (tab, document) => ({op:"page_capture_network", tab, document, window_ms:20000, until:"window",
  include_bodies:false, url_filter:null, max_body_bytes:1000, reload:false});

// Runs each case of a test, prints how it ended, and fails at the end with all that failed: one run must show all.
export function cases(t) {
  const failed = [];
  return {async run(what, body) {
    try {
      await body();
      t.diagnostic(`${what}: OK`);
    } catch (error) {
      failed.push(`${what}: ${error.message}`);
      t.diagnostic(`${what}: FAILED: ${error.message.replace(/\s+/g, " ").slice(0, 1500)}`);
    }
  }, end() { assert.deepEqual(failed, []); }};
}

// Why: Chrome shows its "started debugging this browser" bar at the extension's first attach, and the page is then
//   lower, so a capture taken before the bar is up goes stale at once. That is issue 14448, a matter of page_screenshot
//   and not of what lies under the Cancel button, so the checks there first open the bar.
// What: opens it with one capture, prints the page's size before, during the second after and then what a click with the
//   metrics of that capture answers. A click after a new capture must work, as an agent would do it.
export async function openBar(t, run, {tab, document}, what) {
  const sizes = [], began = Date.now(), look = async () => sizes.push({ms:Date.now() - began, ...(await run(SIZE, tab))});
  const shoot = async () => {
    const shot = await run(ASK, {op:"page_screenshot", tab, document});
    assert.equal(shot.ok, true, JSON.stringify(shot).slice(0, 300));
    return shot.result.metrics;
  };
  // A blank spot at the right edge, half way down the page as that capture saw it.
  const click = metrics => run(ASK, {op:"page_click_at", tab, document, x:metrics.css_width - 20,
    y:Math.floor(metrics.css_height / 2), metrics, dialog:"dismiss"});
  await look();
  const first = await shoot();
  for (let i = 0; i < 10; i++) { await look(); await sleep(100); }
  const stale = await click(first), second = await shoot(), again = await click(second);
  await look();
  const changed = sizes.filter((size, i) => !i || Object.keys(size).some(k => k !== "ms" && size[k] !== sizes[i - 1][k]));
  t.diagnostic(`${what}: page sizes ${JSON.stringify(changed)}`);
  t.diagnostic(`${what}: capture 1 had height ${first.css_height}, its click answered ${stale.ok ? "ok" : stale.error}; capture 2 had height ${second.css_height}, its click answered ${again.ok ? "ok" : again.error}`);
  assert.equal(again.ok, true, `a click after a new capture: ${JSON.stringify(again)}`);
}

// A tab at `url` in front, read once, so that its banner stands. Returns its id and document.
export async function worked(run, url) {
  const {tab} = await run(OPEN, url);
  await run(FRONT, tab);
  return {tab, document:await read(run, tab)};
}
export async function read(run, tab) {
  const ask = {op:"page_read", tab, document:null, scope_ref:null, max_chars:50000, viewport_only:false, include_text:true};
  const {seen, all} = await paintedRead(run, SEEN_READ, ask);
  assert.equal(seen.reply.ok, true, all);
  return seen.reply.result.document;
}
// The button once a press can reach it; fails after 1 s, four looks of the content script.
export async function button(run, tab, what) {
  let at;
  for (let i = 0; i < 10; i++) {
    at = await run(BUTTON, tab);
    if (at?.onTop) return at;
    await sleep(100);
  }
  assert.fail(`${what}: no press can reach the button: ${JSON.stringify(at)}`);
}
// The user presses Cancel at `url` while `ask` runs; `ask` must end as cancelled within 2 s of the press.
export async function cancelled(t, {run, press}, {ask, tab, url, delay = 1500, what, before = async () => {}, how = {}}) {
  let ended = null;
  const work = run(ASK, ask).then(reply => { ended = Date.now(); return reply; });
  work.catch(() => {}); // The browser can be gone before it answers.
  await sleep(delay);
  await before();
  const at = await button(run, tab, what);
  assert.equal(ended, null, `${what}: the work ended by itself`);
  const count = await run(COUNT, tab), began = Date.now();
  const pressed = press(url, at, how); // The answer does not wait for the end of the press.
  pressed.catch(() => {});
  // A press that does not arrive must not cost the whole run of the work.
  const reply = await Promise.race([work, sleep(5000), pressed.then(() => sleep(6000))]), took = ended - began;
  assert.ok(reply, `${what}: no answer 5 s after the press; the press ${await run(BLOCKED, tab) ? "reached" : "never reached"} the worker`);
  assert.deepEqual([reply.error, reply.reason], ["OutcomeUnknown", "user_cancelled"], `${what}: ${JSON.stringify(reply)}`);
  assert.ok(took < 2000, `${what}: the answer took ${took} ms`);
  t.diagnostic(`${what}: the answer took ${took} ms from the press`);
  await pressed;
  await sleep(300); // A click of the same press has reached the worker by then.
  assert.equal(await run(COUNT, tab) - count, 1, `${what}: Cancels of one press`);
  return at;
}
// The line of the banner, as the user sees it: how many of its pixels are white, the last column that has one, and the
//   picture. In a shot, since a page and this extension alike are refused the canvas of the names.
const LINE_BOX = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
  const {x, y, width, height} = chrome.dom.openOrClosedShadowRoot(trustyOverlay.host).querySelector("canvas").getBoundingClientRect();
  return {x, y, width, height};
}}))[0].result`;
const WHITE = `async png => {
  const image = await createImageBitmap(new Blob([Uint8Array.from(atob(png), c => c.charCodeAt(0))]));
  const pen = new OffscreenCanvas(image.width, image.height).getContext("2d");
  pen.drawImage(image, 0, 0);
  const {data} = pen.getImageData(0, 0, image.width, image.height);
  let pixels = 0, last = -1;
  for (let i = 0; i < data.length; i += 4) {
    if (data[i] > 200 && data[i + 1] > 170 && data[i + 2] > 150) { pixels++; last = Math.max(last, (i / 4) % image.width); }
  }
  return {pixels, last, width:image.width};
}`;
export async function line({run, shoot}, tab, url) {
  const box = await run(LINE_BOX, tab), png = await shoot(url, box);
  return {png, box, ...await run(WHITE, png)};
}
// The tab is refused, the first browser_select too; the second one gives it back.
export async function handBack(run, tab) {
  for (const op of ["page_reload", "page_tab"]) assert.equal((await run(ASK, {op, tab})).error, "UserCancelled", op);
  assert.equal((await run(ASK, {op:"page_tab", tab})).ok, true);
}
