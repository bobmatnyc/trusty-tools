// Leased-tab emulation (#11371) against the shipped extension in crates/trusty-browser/extension with a
// mocked chrome.debugger. Each reset path has a test that fails when the path is removed.
// Run: node --test crates/trusty-browser/tests/extension/
import assert from "node:assert/strict";
import {webcrypto} from "node:crypto";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const dir = new URL("../../extension/", import.meta.url);
// #13486: timing.js holds page_timing, which pages.js wires in.
const names = ["pages_read.js", "emulation.js", "pages.js", "worker.js", "codes.js", "pages_frames.js", "panel_link.js",
  "timing.js", "netcapture.js", "pages_text.js", "header_masks.js", "headers.js",
  "cancel.js", "secret_text.js", "console_text.js", "console_read.js", "reload_gate.js", "pages_pin.js", "panel_page.js", "pages_dom.js"]; // #13580, #14053, #14102, #11213, #14813
const [readJs, emulationJs, pagesJs, workerJs, codesJs, framesJs, panelJs, timingJs, netcapJs, textJs, masksJs, headersJs,
  cancelJs, secretTextJs, consoleTextJs, consoleReadJs, reloadGateJs, pinJs, panelPageJs, domJs] =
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

// #12446: `script` answers the script-click injection (pageScriptClick); `scripted` records its points.
const VIEWED = {css_width:800, css_height:600, device_pixel_ratio:1, scroll_x:0, scroll_y:0};
function pages({script = async () => [{documentId:"D1", result:{ok:true}}]} = {}) {
  const dbg = debuggerMock(), scripted = [];
  const chrome = {debugger:dbg.api, tabs:{get:async id => ({id}), getZoom:async () => 1},
    scripting:{async executeScript({target, func, args}) {
      if (func.name === "pageProbe") return [{documentId:"D1", result:["https://a.test", "T", "https://a.test/"]}];
      if (func.name === "pageTarget") return [{documentId:"D1", result:{ok:true, x:5, y:5}}];
      if (func.name === "pageView") return [{documentId:"D1", result:{ok:true, metrics:VIEWED}}];
      if (func.name === "pageScriptClick") { scripted.push(args[0]); return script(target); }
      throw new Error("unexpected " + func.name);
    }}};
  const ctx = vm.createContext({chrome, TextEncoder, URL, setTimeout, clearTimeout});
  for (const source of [readJs, cancelJs, emulationJs, framesJs, timingJs, pinJs, pagesJs]) vm.runInContext(source, ctx);
  const cmds = ctx.TrustyPages.commands({identity:async () => email, grant:async () => ({scope:"profile"}),
    ended:async () => {}, remember:async () => {}, originOf:async () => null});
  const ask = (op, fields, grant = "g") => cmds.command({id:1, op, email, grant, ...fields});
  return {ctx, dbg, ask, cmds, scripted};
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
// #12438: the broker's bound on one worker command.
const PAGE_WAIT = 8000;
const within = async (promise, ms) => {
  let timer;
  try {
    return await Promise.race([promise, new Promise(done => { timer = setTimeout(() => done({timedOut:ms}), ms); })]);
  } finally { clearTimeout(timer); }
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

// #12446: the script click is told it found nothing at the point, so the trusted refusal reaches the caller.
const OBSCURED = async () => [{documentId:"D1", result:{error:"Obscured"}}];
const FRAME_TEXT = "Cannot access a chrome-extension:// URL of different extension";

test("an extension frame in the page names its holder and a next step", async () => {
  const p = pages({script:OBSCURED});
  p.dbg.refusals[1] = FRAME_TEXT;
  const reply = await refusal(p, "page_click", CLICK);
  assert.equal(reply.error, "DebuggerBusy");
  assert.equal(reply.holder, "extension-frame");
  assert.equal(reply.cause, FRAME_TEXT);
  assert.match(reply.next, /password manager.*then retry/);
  // #12438: the remedy names both ways out.
  assert.match(reply.next, /in-page menu or popup.*turn off its site access/);
  assert.deepEqual(methods(p.dbg, 1), [], "no input was sent and nothing was detached");
});

// #12446 (owner decision Duv): the script click runs only after the trusted click's attach was refused with
//   holder "extension-frame" or "unknown". Each test below failed before the change: no reply named a path,
//   and a refused attach always answered DebuggerBusy.
test("a trusted click names its path and never runs the script click", async () => {
  const p = pages();
  const reply = await refusal(p, "page_click", CLICK);
  assert.equal(reply.ok, true, JSON.stringify(reply));
  assert.deepEqual({...reply.result}, {document:"D1", path:"trusted"}, JSON.stringify(reply));
  assert.deepEqual(p.scripted, [], "no script click after a trusted one");
  assert.ok(methods(p.dbg, 1).includes("Input.dispatchMouseEvent"), "the trusted click ran first");
});

test("an extension-frame refusal falls back to a script click", async () => {
  const p = pages();
  p.dbg.refusals[1] = FRAME_TEXT;
  const reply = await refusal(p, "page_click", CLICK);
  assert.equal(reply.ok, true, JSON.stringify(reply));
  assert.deepEqual({...reply.result}, {document:"D1", path:"script", holder:"extension-frame"});
  assert.deepEqual(p.scripted.map(a => ({...a})), [{x:5, y:5}], "one script click at the ref's centre");
  assert.deepEqual(methods(p.dbg, 1), [], "no debugger command ran");
});

test("page_click_at falls back at its point after an unknown refusal", async () => {
  const p = pages();
  p.dbg.refusals[1] = "Cannot attach to this target.";
  const reply = await refusal(p, "page_click_at", {tab:1, document:"D1", x:40, y:30, dialog:"dismiss",
    metrics:{...VIEWED, zoom:1}});
  assert.equal(reply.ok, true, JSON.stringify(reply));
  assert.deepEqual({...reply.result}, {document:"D1", path:"script", holder:"unknown"});
  assert.deepEqual(p.scripted.map(a => ({...a})), [{x:40, y:30}]);
});

test("a script click that cannot find its point answers the refusal", async () => {
  for (const [script, why] of [[OBSCURED, "obscured"],
    [async () => [{documentId:"D1", result:{error:"FrameUnreachable"}}], "frame_unreachable"]]) {
    const p = pages({script});
    p.dbg.refusals[1] = FRAME_TEXT;
    const reply = await refusal(p, "page_click", CLICK);
    assert.equal(reply.ok, false, JSON.stringify(reply));
    assert.equal(reply.error, "DebuggerBusy");
    assert.equal(reply.holder, "extension-frame");
    assert.equal(reply.stage, "attach");
    assert.equal(reply.fallback, why, JSON.stringify(reply));
  }
  // A ref the page no longer holds: nothing was clicked, and no script click was sent.
  const p = pages();
  p.dbg.refusals[1] = FRAME_TEXT;
  const stale = await refusal(p, "page_click_at", {tab:1, document:"D1", x:900, y:30, dialog:"dismiss",
    metrics:{...VIEWED, zoom:1}});
  assert.equal(stale.error, "DebuggerBusy", JSON.stringify(stale));
  assert.equal(stale.fallback, "out_of_viewport");
  assert.deepEqual(p.scripted, []);
});

test("a script click whose injection fails is OutcomeUnknown, never success", async () => {
  const cases = [
    [async () => { throw new Error("Frame with ID 0 was removed."); }, "script_injection_failed"],
    [() => new Promise(() => {}), "script_unanswered"],
    [async () => [{documentId:"D2", result:{ok:true}}], "script_unconfirmed"],
    [async () => [{documentId:"D1", result:null}], "script_unconfirmed"],
  ];
  for (const [script, reason] of cases) {
    const p = pages({script});
    p.dbg.refusals[1] = FRAME_TEXT;
    const reply = await within(refusal(p, "page_click", CLICK), PAGE_WAIT);
    assert.equal(reply.ok, false, JSON.stringify(reply));
    assert.equal(reply.error, "OutcomeUnknown", JSON.stringify(reply));
    assert.equal(reply.reason, reason);
    assert.equal(reply.stage, "script");
  }
});

test("only an extension-frame or unknown attach refusal falls back", async () => {
  // Our own command still holds the tab: holder "trusty-browser" stays a refusal.
  const own = pages();
  const running = await own.ctx.TrustyEmulation.claim(1);
  const busy = await refusal(own, "page_click", CLICK);
  assert.equal(busy.holder, "trusty-browser", JSON.stringify(busy));
  assert.equal(busy.fallback, undefined);
  await running.release(true);
  // An attach Chrome never answered (`hung`, holder "unknown") stays a refusal.
  const hung = pages();
  hung.dbg.hangs[1] = new Promise(() => {});
  const late = await within(refusal(hung, "page_click", CLICK), PAGE_WAIT);
  assert.equal(late.error, "DebuggerBusy", JSON.stringify(late));
  assert.match(late.cause, /did not answer/);
  // page_type_at is not a click: its refusal stays a refusal.
  const typed = pages();
  typed.dbg.refusals[1] = FRAME_TEXT;
  const text = await refusal(typed, "page_type_at", {tab:1, document:"D1", x:4, y:4, dialog:"dismiss",
    metrics:{...VIEWED, zoom:1}, text:"hi"});
  assert.equal(text.error, "DebuggerBusy", JSON.stringify(text));
  assert.deepEqual([...own.scripted, ...hung.scripted, ...typed.scripted], [], "no script click ran");
  // The control: an answered unknown refusal on the same harness does fall back.
  const control = pages();
  control.dbg.refusals[1] = "Cannot attach to this target.";
  assert.equal((await refusal(control, "page_click", CLICK)).result?.path, "script");
});

// #12438: an attach Chrome never answers. Before the change the click waited out the broker's 8 s PAGE_WAIT
//   (OutcomeUnknown) and kept the tab's turn, so every later click read DebuggerBusy holder "trusty-browser".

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
  const p = pages({script:OBSCURED});
  p.dbg.refusals[1] = 'Cannot access contents of url "https://a.test/secret?token=1". Extension manifest must request permission.';
  const reply = await refusal(p, "page_click", CLICK);
  assert.deepEqual({...reply}, {id:1, ok:false, error:"DebuggerBusy", tab:1, holder:"unknown",
    cause:'Cannot access contents of url "<url>". Extension manifest must request permission.',
    next:"Chrome refused the debugger for this page (see cause); reload the tab and retry", stage:"attach",
    fallback:"obscured"});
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
    "pages_frames.js":framesJs, "panel_link.js":panelJs, "timing.js":timingJs, // #13300, #13486
    "netcapture.js":netcapJs, "secret_text.js":secretTextJs, // #13580
    "header_masks.js":masksJs, "headers.js":headersJs, "cancel.js":cancelJs, // #14102, #12983
    "console_text.js":consoleTextJs, "console_read.js":consoleReadJs, "reload_gate.js":reloadGateJs, // #11213
    "pages_text.js":textJs, "pages_pin.js":pinJs, "panel_page.js":panelPageJs, "pages_dom.js":domJs, "indicator.js":""};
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
