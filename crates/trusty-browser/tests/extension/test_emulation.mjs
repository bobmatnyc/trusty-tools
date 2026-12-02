// Leased-tab emulation (#11371) against the shipped extension in crates/trusty-browser/extension with a
// mocked chrome.debugger. Each reset path has a test that fails when the path is removed.
// Run: node --test crates/trusty-browser/tests/extension/
import assert from "node:assert/strict";
import {webcrypto} from "node:crypto";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const dir = new URL("../../extension/", import.meta.url);
const names = ["pages_read.js", "emulation.js", "pages.js", "worker.js", "codes.js", "pages_frames.js"];
const [readJs, emulationJs, pagesJs, workerJs, codesJs, framesJs] =
  await Promise.all(names.map(f => readFile(new URL(f, dir), "utf8")));
const email = "qa@example.org";
const DARK = {javascript:false, color_scheme:"dark", width:1440, height:900};
const RESET = {javascript:true, color_scheme:null, width:0, height:0};
const settle = async () => { for (let i = 0; i < 30; i++) await new Promise(r => setImmediate(r)); };

function event() {
  const fns = [];
  return {addListener(fn){fns.push(fn);}, removeListener(fn){fns.splice(fns.indexOf(fn) >>> 0, 1);},
    fire(...args){for (const fn of [...fns]) fn(...args);}};
}

// A chrome.debugger that tracks attachments and the CDP commands each tab received.
// #12244: a second attach from this extension fails with Chrome 148's text; `refusals` maps a tab to the text
//   Chrome gives for a page it will not let any extension debug.
// #12438: `hangs` maps a tab to a promise its attach awaits first (one that never settles is a hung attach);
//   `stalls` maps a CDP method (or "Input.dispatchMouseEvent:<type>") to a promise that command awaits.
function debuggerMock({attached = [], slow = false, refusals = {}, hangs = {}, stalls = {}} = {}) {
  const on = new Set(), log = [];
  return {on, log, refusals, hangs, stalls, api:{
    onDetach:event(), onEvent:event(),
    async attach({tabId}) {
      if (hangs[tabId]) await hangs[tabId];
      if (refusals[tabId]) throw new Error(refusals[tabId]);
      if (on.has(tabId)) throw new Error(`Another debugger is already attached to the tab with id: ${tabId}.`);
      on.add(tabId); log.push(["attach", tabId]);
    },
    async detach({tabId}) { if (!on.delete(tabId)) throw new Error("not attached"); log.push(["detach", tabId]); },
    async sendCommand({tabId}, method, params) {
      if (!on.has(tabId)) throw new Error("not attached");
      log.push([method, tabId, params]);
      const stall = stalls[method] ?? stalls[`${method}:${params?.type}`];
      if (stall) await stall;
      if (method === "Runtime.evaluate") return {};
      return {};
    },
    async getTargets() { if (slow) await settle(); return attached.map(tabId => ({tabId, attached:true})); },
  }};
}

function pages() {
  const dbg = debuggerMock();
  const chrome = {debugger:dbg.api, tabs:{get:async id => ({id})},
    scripting:{async executeScript({target, func}) {
      if (func.name === "pageProbe") return [{documentId:"D1", result:["https://a.test", "T", "https://a.test/"]}];
      if (func.name === "pageTarget") return [{documentId:"D1", result:{ok:true, x:5, y:5}}];
      throw new Error("unexpected " + func.name);
    }}};
  const ctx = vm.createContext({chrome, TextEncoder, URL, setTimeout, clearTimeout});
  for (const source of [readJs, emulationJs, framesJs, pagesJs]) vm.runInContext(source, ctx);
  const cmds = ctx.TrustyPages.commands({identity:async () => email, grant:async () => ({scope:"profile"}),
    ended:async () => {}, remember:async () => {}, originOf:async () => null});
  const ask = (op, fields, grant = "g") => cmds.command({id:1, op, email, grant, ...fields});
  return {ctx, dbg, ask, cmds};
}
const methods = (dbg, tab) => dbg.log.filter(e => e[1] === tab).map(e => e[0]);

test("emulation sets JavaScript, color scheme and viewport, and holds the attachment", async () => {
  const p = pages();
  const reply = await p.ask("page_emulate", {tab:1, ...DARK});
  assert.deepEqual(JSON.parse(JSON.stringify(reply.result)), DARK);
  assert.deepEqual(methods(p.dbg, 1), ["attach", "Emulation.setScriptExecutionDisabled",
    "Emulation.setEmulatedMedia", "Emulation.setDeviceMetricsOverride"]);
  const sent = Object.fromEntries(p.dbg.log.filter(e => e[1] === 1 && e[2]).map(e => [e[0], e[2]]));
  assert.equal(sent["Emulation.setScriptExecutionDisabled"].value, true);
  assert.equal(sent["Emulation.setEmulatedMedia"].features[0].value, "dark");
  assert.equal(sent["Emulation.setDeviceMetricsOverride"].width, 1440);
  assert.ok(p.dbg.on.has(1), "the attachment is held, so Chrome keeps the overrides");
  // Light scheme, JavaScript back on, viewport cleared: the same held attachment.
  await p.ask("page_emulate", {tab:1, javascript:true, color_scheme:"light", width:0, height:0});
  assert.equal(p.dbg.log.filter(e => e[0] === "attach").length, 1);
  assert.equal(p.dbg.log.at(-1)[0], "Emulation.clearDeviceMetricsOverride");
});

test("the defaults reset the tab and detach", async () => {
  const p = pages();
  await p.ask("page_emulate", {tab:1, ...DARK});
  const reply = await p.ask("page_emulate", {tab:1, ...RESET});
  assert.deepEqual(JSON.parse(JSON.stringify(reply.result)), RESET);
  assert.ok(!p.dbg.on.has(1));
  assert.equal(p.dbg.log.at(-1)[0], "detach");
  assert.ok(methods(p.dbg, 1).includes("Emulation.clearDeviceMetricsOverride"));
  // A reset of a tab that was never emulated attaches nothing.
  await p.ask("page_emulate", {tab:2, ...RESET});
  assert.deepEqual(methods(p.dbg, 2), []);
});

test("a malformed emulation frame is refused before any attach", async () => {
  const p = pages();
  for (const bad of [{...DARK, color_scheme:"dim"}, {...DARK, width:1440, height:0}, {...DARK, javascript:"no"},
    {...DARK, width:10001}]) {
    await assert.rejects(p.ask("page_emulate", {tab:1, ...bad}), e => e.message === "InvalidRequest");
  }
  assert.deepEqual(p.dbg.log, []);
});

test("a click on an emulated tab shares the held attachment and keeps it", async () => {
  const p = pages();
  await p.ask("page_emulate", {tab:1, ...DARK});
  const reply = await p.ask("page_click", {tab:1, document:"D1", ref:"1.0", dialog:"dismiss"});
  assert.equal(reply.ok, true);
  assert.ok(p.dbg.on.has(1), "act() left the emulation attachment in place");
  assert.equal(p.dbg.log.filter(e => e[0] === "attach").length, 1, "no second attach, so no DebuggerBusy");
  // Without emulation, act() attaches and detaches on its own.
  await p.ask("page_click", {tab:3, document:"D1", ref:"1.0", dialog:"dismiss"});
  assert.deepEqual([methods(p.dbg, 3)[0], methods(p.dbg, 3).at(-1)], ["attach", "detach"]);
});

// #12244: the holder-naming paths of a refused attach. Each failed before the change with a bare
//   {"error":"DebuggerBusy","tab":1} (or, for two clicks, a DebuggerBusy second click).
const CLICK = {tab:1, document:"D1", ref:"1.0", dialog:"dismiss"};
const refusal = async (p, op, fields) => {
  try { return await p.ask(op, fields); } catch (error) { return p.cmds.failure({id:1, op}, error); }
};

test("a leftover attachment of ours is detached and the click lands", async () => {
  const p = pages();
  p.dbg.on.add(1); // a previous act's detach failed, or a worker restart lost track of it
  const reply = await refusal(p, "page_click", CLICK);
  assert.equal(reply.ok, true, JSON.stringify(reply));
  assert.deepEqual(methods(p.dbg, 1).slice(0, 2), ["detach", "attach"]);
  assert.equal(methods(p.dbg, 1).at(-1), "detach");
  assert.ok(!p.dbg.on.has(1));
});

test("two clicks on one tab take turns instead of refusing DebuggerBusy", async () => {
  const p = pages();
  const replies = await Promise.all([refusal(p, "page_click", CLICK), refusal(p, "page_click", CLICK)]);
  assert.deepEqual(replies.map(r => r.ok), [true, true], JSON.stringify(replies));
  const turns = methods(p.dbg, 1).filter(m => m === "attach" || m === "detach");
  assert.deepEqual(turns, ["attach", "detach", "attach", "detach"]);
});

test("a click behind a command still running is named and never detaches it", async () => {
  const p = pages();
  const running = await p.ctx.TrustyEmulation.claim(1); // holds its turn past the 2 s wait
  const reply = await refusal(p, "page_click", CLICK);
  assert.equal(reply.holder, "trusty-browser", JSON.stringify(reply));
  assert.match(reply.next, /still running; retry after it returns/);
  assert.ok(p.dbg.on.has(1), "the running command keeps its attachment");
  await running.release(true);
  assert.equal((await refusal(p, "page_click", CLICK)).ok, true);
});

test("an extension frame in the page names its holder and a next step", async () => {
  const p = pages();
  p.dbg.refusals[1] = "Cannot access a chrome-extension:// URL of different extension";
  const reply = await refusal(p, "page_click", CLICK);
  assert.equal(reply.error, "DebuggerBusy");
  assert.equal(reply.holder, "extension-frame");
  assert.equal(reply.cause, "Cannot access a chrome-extension:// URL of different extension");
  assert.match(reply.next, /password manager.*then retry/);
  // #12438: the remedy names both ways out.
  assert.match(reply.next, /in-page menu or popup.*turn off its site access/);
  assert.deepEqual(methods(p.dbg, 1), [], "no input was sent and nothing was detached");
});

// #12438: an attach Chrome never answers. Before the change the click waited out the broker's 8 s PAGE_WAIT
//   (OutcomeUnknown) and kept the tab's turn, so every later click read DebuggerBusy holder "trusty-browser".
const PAGE_WAIT = 8000;
const within = async (promise, ms) => {
  let timer;
  try {
    return await Promise.race([promise, new Promise(done => { timer = setTimeout(() => done({timedOut:ms}), ms); })]);
  } finally { clearTimeout(timer); }
};

test("an attach that never answers is refused by name and frees the tab's turn", async () => {
  const p = pages();
  p.dbg.hangs[1] = new Promise(() => {});
  const started = Date.now();
  const reply = await within(refusal(p, "page_click", CLICK), PAGE_WAIT);
  const took = Date.now() - started;
  assert.equal(reply.error, "DebuggerBusy", JSON.stringify(reply));
  assert.ok(took < 5000, `refused after ${took} ms, past act's 5 s bound`);
  assert.equal(reply.holder, "unknown");
  assert.equal(reply.stage, "attach");
  assert.match(reply.cause, /did not answer/);
  assert.match(reply.next, /in-page menu or popup.*then retry/);
  delete p.dbg.hangs[1];
  const next = await within(refusal(p, "page_click", CLICK), PAGE_WAIT);
  assert.notEqual(next.holder, "trusty-browser", JSON.stringify(next));
  assert.equal(next.ok, true, JSON.stringify(next));
});

test("an attach that answers after the bound is detached, not leaked", async () => {
  const p = pages();
  let answer;
  p.dbg.hangs[1] = new Promise(done => { answer = done; });
  const reply = await within(refusal(p, "page_click", CLICK), PAGE_WAIT);
  assert.equal(reply.error, "DebuggerBusy", JSON.stringify(reply));
  answer();
  await settle();
  assert.ok(!p.dbg.on.has(1), "the late attachment was released");
  assert.deepEqual(methods(p.dbg, 1), ["attach", "detach"]);
});

// #12438 (critic): a late attach that lands while a newer claim's turn is registered, and that claim is refused,
//   was left attached; it is detached once that turn ends.
test("a late attach behind a newer refused claim is detached once that turn ends", async () => {
  const p = pages();
  let answer;
  p.dbg.hangs[1] = new Promise(done => { answer = done; });
  const first = await within(refusal(p, "page_click", CLICK), PAGE_WAIT);
  assert.equal(first.error, "DebuggerBusy", JSON.stringify(first));
  p.dbg.hangs[1] = new Promise(() => {}); // the newer claim's own attach never answers
  const newer = p.ctx.TrustyEmulation.claim(1).catch(error => error);
  await settle();
  answer();
  await settle();
  assert.ok(p.dbg.on.has(1), "the late attach landed while the newer turn is registered");
  assert.equal((await newer).fields.holder, "unknown", "the newer claim is refused");
  await settle();
  assert.ok(!p.dbg.on.has(1), "the late attachment was released after the newer turn ended");
});

// #12438: a click that stalls names the step it reached. Before any input it is `page_enable` (or `target`,
//   `input_check`); from the first Input event on it is `dispatch`, and the outcome stays OutcomeUnknown.
test("a click that stalls before any input names the stage it reached", async () => {
  const p = pages();
  p.dbg.stalls["Page.enable"] = new Promise(() => {});
  const reply = await within(refusal(p, "page_click", CLICK), PAGE_WAIT);
  assert.equal(reply.error, "OutcomeUnknown", JSON.stringify(reply));
  assert.equal(reply.stage, "page_enable", JSON.stringify(reply));
  assert.equal(methods(p.dbg, 1).filter(m => m.startsWith("Input.")).length, 0, "no input was sent");
  assert.ok(!p.dbg.on.has(1), "the attachment and the turn were released");
  delete p.dbg.stalls["Page.enable"];
  assert.equal((await within(refusal(p, "page_click", CLICK), PAGE_WAIT)).ok, true);
});

test("a click that stalls in a mouse event is OutcomeUnknown at stage dispatch", async () => {
  const p = pages();
  p.dbg.stalls["Input.dispatchMouseEvent:mousePressed"] = new Promise(() => {});
  const reply = await within(refusal(p, "page_click", CLICK), PAGE_WAIT);
  assert.equal(reply.error, "OutcomeUnknown", JSON.stringify(reply));
  assert.equal(reply.stage, "dispatch", JSON.stringify(reply));
  assert.equal(reply.reason, "timed_out");
});

test("an unknown attach refusal passes Chrome's text through without its URL", async () => {
  const p = pages();
  p.dbg.refusals[1] = 'Cannot access contents of url "https://a.test/secret?token=1". Extension manifest must request permission.';
  const reply = await refusal(p, "page_click", CLICK);
  assert.deepEqual({...reply}, {id:1, ok:false, error:"DebuggerBusy", tab:1, holder:"unknown",
    cause:'Cannot access contents of url "<url>". Extension manifest must request permission.',
    next:"Chrome refused the debugger for this page (see cause); reload the tab and retry", stage:"attach"});
  const emulate = await refusal(p, "page_emulate", {tab:1, ...DARK});
  assert.equal(emulate.holder, "unknown", "page_emulate names the holder the same way");
});

test("grant_end resets the tabs that grant emulated", async () => {
  const p = pages();
  await p.ask("page_emulate", {tab:1, ...DARK});
  await p.ask("grant_end", {reason:"revoked", last:true});
  assert.ok(!p.dbg.on.has(1));
});

test("a command under another grant resets the emulated tab first", async () => {
  const p = pages();
  await p.ask("page_emulate", {tab:1, ...DARK});
  await p.ask("page_tab", {tab:1}, "other");
  assert.ok(!p.dbg.on.has(1));
  assert.ok(methods(p.dbg, 1).includes("Emulation.clearDeviceMetricsOverride"));
});

test("a debugger detached by Chrome forgets the tab", async () => {
  const p = pages();
  await p.ask("page_emulate", {tab:1, ...DARK});
  p.dbg.on.delete(1);
  p.dbg.api.onDetach.fire({tabId:1}, "canceled_by_user");
  assert.equal(p.ctx.TrustyEmulation.held(1), false);
});

// The service worker with a fake native port, as test_worker_pairing.mjs builds it.
async function worker({attached = [], slow = false} = {}) {
  const dbg = debuggerMock({attached, slow});
  for (const tabId of attached) dbg.on.add(tabId);
  const native = {onMessage:event(), onDisconnect:event(), postMessage(){}, disconnect(){}};
  const store = {pairing:{profile:"5f0c6b1e-2d4a-4c8e-9b7a-1e2f3a4b5c6d", email, key:"a".repeat(64)}};
  const session = {incarnation:"epoch-1"};
  const chrome = {debugger:dbg.api,
    runtime:{id:"jabfhcolknbbdajilgpficniedhcfahc", onConnect:event(), onMessage:event(), onStartup:event(),
      onInstalled:event(), getManifest:() => ({version:"0.2.0"}), reload(){},
      connectNative:() => { dbg.log.push(["connectNative"]); return native; }},
    storage:{local:{setAccessLevel:async () => {}, set:async () => {}, remove:async () => {},
      get:async keys => Object.fromEntries([keys].flat().map(k => [k, structuredClone(store[k])]))},
    session:{get:async key => ({[key]:session[key]}), set:async data => { Object.assign(session, data); }}},
    identity:{getProfileUserInfo:async () => ({email}), onSignInChanged:event()},
    scripting:{getRegisteredContentScripts:async () => [], unregisterContentScripts:async () => {}},
    alarms:{onAlarm:event(), create(){}}, tabs:{get:async id => ({id})}};
  const scripts = {"pages.js":pagesJs, "pages_read.js":readJs, "codes.js":codesJs, "emulation.js":emulationJs,
    "pages_frames.js":framesJs,
    "indicator.js":""};
  const ctx = vm.createContext({chrome, crypto:webcrypto, TextEncoder, URL,
    TrustyControlIndicator:{clear(){}, clearAll(){}, grants:async () => {}}, setTimeout:() => 0, clearTimeout(){}});
  ctx.importScripts = (...files) => { for (const f of files) vm.runInContext(scripts[f], ctx); };
  vm.runInContext(workerJs, ctx);
  await settle();
  return {ctx, dbg, native};
}

test("a dropped native port resets every emulated tab", async () => {
  const w = await worker();
  await w.ctx.TrustyEmulation.apply({tab:4, grant:"g", ...DARK});
  assert.ok(w.dbg.on.has(4));
  w.native.onDisconnect.fire();
  await settle();
  assert.ok(!w.dbg.on.has(4), "the broker link is gone, so is the emulation");
});

test("a worker start releases an attachment a previous run left", async () => {
  const w = await worker({attached:[9]});
  assert.ok(!w.dbg.on.has(9));
});

// A slow sweep still finishes before the native port opens, so it cannot detach an act() attachment.
test("the worker connects only after the start sweep", async () => {
  const w = await worker({attached:[9], slow:true});
  await settle();
  const order = w.dbg.log.map(e => e[0]);
  assert.ok(order.includes("connectNative"), String(order));
  assert.ok(order.indexOf("detach") < order.indexOf("connectNative"), String(order));
});
