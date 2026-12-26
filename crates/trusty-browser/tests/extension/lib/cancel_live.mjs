// #12983: what the real-Chromium tests of the Cancel button share: a tab the agent worked in, the user's press while an
// op runs, and the way back. Used by test_cancel_live.mjs, test_cancel_noscript_live.mjs, test_cancel_dialogs_live.mjs.
import assert from "node:assert/strict";
import {fileURLToPath} from "node:url";
import {ASK, BUTTON} from "./cancel_under.mjs";
import {OPEN, paintedRead, sleep} from "./chromium.mjs";

export const FIXTURE = fileURLToPath(new URL("../fixtures/cancel_overlay.html", import.meta.url));
const SEEN_READ = `async ask => ({reply:await (${ASK})(ask)})`;
const FRONT = `async tab => { await chrome.tabs.update(tab, {active:true}); await new Promise(done => setTimeout(done, 500)); }`;
export const PAGE = `async ({tab, call, arg}) => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[call, arg ?? null],
  func:async (call, arg) => (await window[call](arg)) ?? null}))[0].result`;
export const BLOCKED = "tab => TrustyCancel.blocked(tab)";
// Stands in for the native port, whose loss would end the cancelled state in the middle of a test.
export const PRELUDE = `{
  const event = {addListener() {}};
  chrome.identity.getProfileUserInfo = async () => ({email:"qa@example.org"});
  chrome.runtime.connectNative = () => ({onMessage:event, onDisconnect:event, postMessage() {}, disconnect() {}});
}`;
export const capture = (tab, document) => ({op:"page_capture_network", tab, document, window_ms:20000, until:"window",
  include_bodies:false, url_filter:null, max_body_bytes:1000, reload:false});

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
export async function cancelled(t, {run, press}, {ask, tab, url, delay = 1500, what, before = async () => {}}) {
  let ended = null;
  const work = run(ASK, ask).then(reply => { ended = Date.now(); return reply; });
  work.catch(() => {}); // The browser can be gone before it answers.
  await sleep(delay);
  await before();
  const at = await button(run, tab, what);
  assert.equal(ended, null, `${what}: the work ended by itself`);
  const began = Date.now();
  await press(url, at);
  // A press that does not arrive must not cost the whole run of the work.
  const reply = await Promise.race([work, sleep(5000)]), took = ended - began;
  assert.ok(reply, `${what}: no answer 5 s after the press; the press ${await run(BLOCKED, tab) ? "reached" : "never reached"} the worker`);
  assert.deepEqual([reply.error, reply.reason], ["OutcomeUnknown", "user_cancelled"], `${what}: ${JSON.stringify(reply)}`);
  assert.ok(took < 2000, `${what}: the answer took ${took} ms`);
  t.diagnostic(`${what}: the answer took ${took} ms from the press`);
  return at;
}
// The tab is refused, the first browser_select too; the second one gives it back.
export async function handBack(run, tab) {
  for (const op of ["page_reload", "page_tab"]) assert.equal((await run(ASK, {op, tab})).error, "UserCancelled", op);
  assert.equal((await run(ASK, {op:"page_tab", tab})).ok, true);
}
