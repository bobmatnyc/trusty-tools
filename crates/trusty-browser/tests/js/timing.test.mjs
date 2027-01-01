// #13486: the rendering timing observer (extension/timing.js) on a recording fake Chrome.
// The in-page observer runs against a fake performance timeline seeded with secrets; the worker path runs
// through the real pages.js command table, so the recording covers every Chrome call one page_timing makes.
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const dir = new URL("../../extension/", import.meta.url);
const [readJs, cancelJs, emulationJs, framesJs, timingJs, pinJs, pagesJs] = await Promise.all(
  ["pages_read.js", "cancel.js", "emulation.js", "pages_frames.js", "timing.js", "pages_pin.js", "pages.js"].map(f => readFile(new URL(f, dir), "utf8")));
const email = "qa@example.org";
const SECRET = "SECRET-13486";
const UUID = "0f8fad5b-d9cb-469f-a165-70867728950e";
// #13486: an opaque token segment (20 characters, uppercase) is masked; a 19-character word and a lowercase
//   word slug are kept.
const OPAQUE = "tok_AbCdEfGhIjKlMnOp", WORD = "nineteen-characters", SLUG = "portfolio-summary-dashboard";
const ALL = ["navigation", "paint", "lcp", "interaction", "layout_shift"];
const settle = async () => { for (let i = 0; i < 20; i++) await new Promise(r => setImmediate(r)); };
// Values built in the vm realm compare by shape, not by prototype.
const plain = value => JSON.parse(JSON.stringify(value));

// An element as a page would hold it: everything but the tag name is page data.
const element = tagName => ({tagName, id:SECRET + "-id", className:SECRET + "-class", textContent:SECRET + " text",
  getAttribute:() => SECRET, outerHTML:`<${tagName} data-token="${SECRET}">`});

// A page context for pageTiming: a performance timeline whose entries carry secrets beside the timings.
function pageContext({hidden = false, visibility = null, clicks = 1} = {}) {
  const buffered = {
    "largest-contentful-paint":[{startTime:810.04, renderTime:812.06, loadTime:0, size:48000, element:element("IMG"),
      url:`https://cdn.example/hero.png?sig=${SECRET}`, id:SECRET}],
    event:[{name:"click", interactionId:7, startTime:1500, duration:96, processingStart:1508.25, processingEnd:1540.5,
      target:element("BUTTON")}, ...Array.from({length:clicks - 1}, (_, i) => ({name:"keydown", interactionId:8 + i,
      startTime:1700 + i, duration:40, processingStart:1701, processingEnd:1710, target:element("INPUT")})),
      {name:"pointermove", interactionId:0, startTime:1400, duration:20, processingStart:1401,
      processingEnd:1402, target:element("DIV")}],
    "layout-shift":[{startTime:900, value:0.0512, hadRecentInput:false, sources:[{node:element("P")}]},
      {startTime:1600, value:0.3, hadRecentInput:true, sources:[]}],
  };
  const observers = [];
  class PerformanceObserver {
    static supportedEntryTypes = ["navigation", "paint", "largest-contentful-paint", "event", "layout-shift",
      ...(visibility ? ["visibility-state"] : [])];
    constructor(cb) { this.cb = cb; this.records = []; this.live = false; observers.push(this); }
    observe({type, buffered:replay}) { this.live = true; if (replay) this.records.push(...(buffered[type] || [])); }
    takeRecords() { const out = this.records; this.records = []; return out; }
    disconnect() { this.live = false; }
  }
  const entries = {
    navigation:[{type:"navigate", name:`https://app.example/portfolio/12345?token=${SECRET}`, responseStart:120.04,
      domContentLoadedEventEnd:640.55, loadEventEnd:980, transferSize:5120, serverTiming:[{name:SECRET}]}],
    paint:hidden ? [] : [{name:"first-paint", startTime:700.01}, {name:"first-contentful-paint", startTime:701.26}],
    "visibility-state":visibility ? [{name:visibility, startTime:0}] : [],
  };
  const ctx = vm.createContext({
    PerformanceObserver, setTimeout, clearTimeout, URL,
    performance:{getEntriesByType:type => entries[type] || []},
    location:{protocol:"https:", origin:"https://app.example",
      pathname:`/portfolio/12345/summary/${UUID}/${WORD}/${OPAQUE}/${SLUG}`,
      href:`https://app.example/portfolio/12345/summary/${UUID}?token=${SECRET}#${SECRET}`,
      search:`?token=${SECRET}`, hash:`#${SECRET}`},
    document:{visibilityState:hidden ? "hidden" : "visible", cookie:`session=${SECRET}`, title:SECRET,
      body:{innerText:SECRET}},
  });
  const timing = new vm.Script(timingJs);
  timing.runInContext(ctx);
  return {ctx, observers, run:settings => ctx.TrustyTiming.pageTiming({kinds:ALL, windowMs:0, maxEntries:50,
    stopKey:"__trustyTimingStop", ...settings})};
}

test("the in-page observer returns origin plus path and tag names only, and leaves no observer", async () => {
  const page = pageContext();
  const out = plain(await page.run({}));
  const text = JSON.stringify(out);
  assert.ok(!text.includes(SECRET), text);
  assert.ok(!text.includes("?") && !text.includes("#"), text);
  assert.equal(out.page, `https://app.example/portfolio/:id/summary/:id/${WORD}/:id/${SLUG}`);
  assert.deepEqual(out.lcp, {time_ms:812.1, size:48000, element:"img"});
  assert.deepEqual(out.interactions, [{kind:"click", start_ms:1500, duration_ms:96, input_delay_ms:8.3,
    processing_ms:32.3, presentation_delay_ms:55.5, target:"button"}]);
  assert.deepEqual(out.layout_shift, {score:0.0512, count:1, entries:[{start_ms:900, value:0.0512}]});
  assert.deepEqual(out.paint, {first_paint_ms:700, first_contentful_paint_ms:701.3});
  assert.equal(out.navigation.ttfb_ms, 120);
  assert.equal(out.loaded_hidden, false);
  assert.ok(page.observers.length === 3 && page.observers.every(o => !o.live), "every observer disconnected");
  assert.equal(page.ctx.__trustyTimingStop, undefined, "no stop slot left behind");
});

test("the in-page observer caps each list and counts what it cut", async () => {
  const out = plain(await pageContext({clicks:3}).run({maxEntries:2, kinds:["interaction", "layout_shift"]}));
  assert.deepEqual(Object.keys(out).filter(k => ["navigation", "paint", "lcp"].includes(k)), []);
  assert.deepEqual(out.interactions.map(i => i.kind), ["click", "keydown"]);
  assert.deepEqual(out.truncated, {interactions:1, layout_shift:0});
});

test("a tab that loaded hidden is flagged by its first visibility-state entry", async () => {
  assert.equal((await pageContext({visibility:"hidden"}).run({})).loaded_hidden, true);
  assert.equal((await pageContext({visibility:"visible"}).run({})).loaded_hidden, false);
  assert.equal((await pageContext({hidden:true}).run({})).loaded_hidden, true, "no paint and hidden now");
});

test("the result carries no query, cookie, header, token or page text", () => {
  const {ctx} = pageContext();
  const raw = {ok:true, stopped:null, loaded_hidden:false, page:`https://u:${SECRET}@app.example/a/42/${WORD}/${OPAQUE}/${SLUG}?token=${SECRET}#x`,
    cookie:SECRET, headers:{Authorization:SECRET}, text:SECRET,
    navigation:{type:"navigate", ttfb_ms:1, dom_content_loaded_ms:2, load_ms:3, transfer_size:4, name:SECRET},
    paint:{first_paint_ms:5, first_contentful_paint_ms:null, url:SECRET},
    lcp:{time_ms:6, size:7, element:`img id="${SECRET}"`, url:SECRET},
    interactions:[{kind:"click", start_ms:1, duration_ms:2, input_delay_ms:3, processing_ms:4,
      presentation_delay_ms:5, target:SECRET}],
    layout_shift:{score:0.1, count:1, entries:[{start_ms:1, value:0.1, sources:SECRET}]},
    truncated:{interactions:0, layout_shift:0}};
  const req = {document:"D1", kinds:ALL, max_entries:50};
  const out = plain(ctx.TrustyTiming.summarize(raw, req, null));
  const text = JSON.stringify(out);
  assert.ok(!text.includes(SECRET), text);
  assert.equal(out.page, `https://app.example/a/:id/${WORD}/:id/${SLUG}`);
  assert.equal(out.lcp.element, null);
  assert.equal(out.interactions[0].target, null);
  assert.deepEqual(Object.keys(out), ["document", "page", "drawn", "drawn_reason", "stopped", "navigation", "paint",
    "lcp", "interactions", "layout_shift", "truncated"]);
  // A kind the caller did not ask for is absent; background_load nulls lcp and keeps the rest.
  const some = plain(ctx.TrustyTiming.summarize({...raw, loaded_hidden:true}, {...req, kinds:["lcp", "paint"]}, null));
  assert.deepEqual(Object.keys(some), ["document", "page", "drawn", "drawn_reason", "stopped", "paint", "lcp", "truncated"]);
  assert.equal(some.lcp, null);
  assert.equal(some.drawn, false);
  assert.equal(some.drawn_reason, "background_load");
});

// The worker side: the real pages.js command table over a fake Chrome that records every call.
function worker({hidden = true, busy = false, timing, sameDocAfterFailure = true, fastTimers = false} = {}) {
  const calls = [];
  let doc = "D1";
  const answer = timing || (async () => [{documentId:"D1", result:{ok:true, stopped:null, loaded_hidden:false,
    page:"https://app.example/x", navigation:null, paint:null, lcp:null, interactions:[], layout_shift:null,
    truncated:{interactions:0, layout_shift:0}}}]);
  const chrome = {
    tabs:{get:async id => { calls.push(["tabs.get", id]); return {id}; },
      update:async (...a) => { calls.push(["tabs.update", ...a]); }, reload:async (...a) => { calls.push(["tabs.reload", ...a]); }},
    windows:{update:async (...a) => { calls.push(["windows.update", ...a]); }},
    debugger:{
      attach:async ({tabId}) => { calls.push(["debugger.attach", tabId]); if (busy) throw new Error("Cannot attach to this target"); },
      detach:async ({tabId}) => { calls.push(["debugger.detach", tabId]); },
      sendCommand:async ({tabId}, method, params) => { calls.push(["cdp", method, params]); },
      onDetach:{addListener(){}}, onEvent:{addListener(){}, removeListener(){}},
    },
    scripting:{executeScript:async ({target, func, args}) => {
      calls.push(["executeScript", func.name, target.documentIds?.[0] ?? null, args?.[0]]);
      if (func.name === "pageProbe") {
        return [{documentId:doc, result:["https://app.example", "T", "https://app.example/x", hidden ? "hidden" : "visible"]}];
      }
      if (func.name === "pageTiming") {
        const out = await answer(args[0]);
        if (!sameDocAfterFailure) doc = "D2";
        return out;
      }
      if (func.name === "pageTimingStop") return [{documentId:doc, result:null}];
      throw new Error("unexpected " + func.name);
    }},
  };
  const timers = fastTimers ? {setTimeout:fn => setTimeout(fn, 0), clearTimeout} : {setTimeout, clearTimeout};
  const ctx = vm.createContext({chrome, URL, TextEncoder, Date, crypto, ...timers});
  for (const source of [readJs, cancelJs, emulationJs, framesJs, timingJs, pinJs, pagesJs]) vm.runInContext(source, ctx);
  const cmds = ctx.TrustyPages.commands({identity:async () => email, grant:async () => ({scope:"profile"}),
    ended:async () => {}, remember:async () => {}, originOf:async () => null});
  const frame = extra => ({id:"c1", op:"page_timing", email, grant:"g-1", tab:7, document:"D1", kinds:ALL, window_ms:0,
    max_entries:50, focus_emulation:false, ...extra});
  const run = async extra => {
    try { return await cmds.command(frame(extra)); } catch (error) { return cmds.failure(frame(extra), error); }
  };
  // Every call that can change the tab, the page or the browser; reads and the attach plumbing are left out.
  const changes = () => calls.filter(([kind, method]) => kind === "cdp" || kind === "tabs.update" ||
    kind === "tabs.reload" || kind === "windows.update").map(([kind, method, params]) => kind === "cdp" ?
    `${method} ${JSON.stringify(params)}` : kind);
  return {ctx, calls, run, changes};
}
const ENABLE = 'Emulation.setFocusEmulationEnabled {"enabled":true}';
const RESTORE = 'Emulation.setFocusEmulationEnabled {"enabled":false}';

test("a hidden tab is observed drawn and its focus emulation restored", async () => {
  const w = worker();
  const reply = await w.run({focus_emulation:true});
  assert.equal(reply.ok, true, JSON.stringify(reply));
  assert.equal(reply.result.drawn, true);
  assert.equal(reply.result.drawn_reason, null);
  assert.deepEqual(w.changes(), [ENABLE, RESTORE]);
  // The attachment it made is detached, and the observer ran in the lease's document only.
  assert.deepEqual(w.calls.filter(([k]) => k.startsWith("debugger.")).map(([k]) => k), ["debugger.attach", "debugger.detach"]);
  assert.ok(w.calls.filter(([k]) => k === "executeScript").every(([, , d]) => d === null || d === "D1"));
  assert.ok(!w.calls.some(([k, m]) => k === "cdp" && String(m).startsWith("Input.")), "no input");
});

test("focus emulation is restored when the observer fails, is cancelled or times out", async () => {
  const exits = {
    error:worker({timing:async () => { throw new Error("Frame was removed"); }}),
    unsupported:worker({timing:async () => [{documentId:"D1", result:{error:"ObserveUnsupported"}}]}),
    cancel:worker({timing:args => new Promise(done => setTimeout(() => done([{documentId:"D1", result:{ok:true,
      stopped:"cancelled", loaded_hidden:false, page:"https://app.example/x", truncated:{}}}]), args.windowMs > 0 ? 50 : 0))}),
    timeout:worker({timing:() => new Promise(() => {}), fastTimers:true}),
  };
  const pending = exits.cancel.run({window_ms:30000, focus_emulation:true});
  await settle();
  await exits.cancel.ctx.TrustyTiming.cancelGrant("g-1");
  const replies = {cancel:await pending};
  for (const name of ["error", "unsupported", "timeout"]) replies[name] = await exits[name].run({focus_emulation:true});
  assert.equal(replies.error.error, "ObserveUnsupported");
  assert.equal(replies.unsupported.error, "ObserveUnsupported");
  assert.equal(replies.timeout.error, "BrowserDisconnected");
  assert.equal(replies.timeout.reason, "observer_timeout");
  assert.equal(replies.cancel.ok, true, JSON.stringify(replies.cancel));
  assert.equal(replies.cancel.result.stopped, "cancelled");
  assert.ok(exits.cancel.calls.some(([k, f]) => k === "executeScript" && f === "pageTimingStop"), "the stop was injected");
  for (const [name, w] of Object.entries(exits)) {
    assert.deepEqual(w.changes(), [ENABLE, RESTORE], name);
    assert.equal(w.calls.filter(([k]) => k === "debugger.detach").length, 1, name);
  }
});

test("without focus emulation, or with the debugger busy, the tab is observed as it is", async () => {
  const off = worker();
  const plain = await off.run({});
  assert.equal(plain.result.drawn, false);
  assert.equal(plain.result.drawn_reason, "hidden_tab");
  assert.deepEqual(off.changes(), []);
  const busy = worker({busy:true});
  const held = await busy.run({focus_emulation:true});
  assert.equal(held.ok, true, JSON.stringify(held));
  assert.equal(held.result.drawn_reason, "debugger_busy");
  assert.deepEqual(busy.changes(), []);
  const shown = worker({hidden:false});
  const seen = await shown.run({focus_emulation:true});
  assert.equal(seen.result.drawn, true);
  assert.deepEqual(shown.changes(), [], "a visible tab is never attached");
  assert.ok(!shown.calls.some(([k]) => k === "debugger.attach"));
});

test("page_timing refuses a code-like setting and a moved document before anything runs", async () => {
  const w = worker();
  for (const extra of [{script:"alert(1)"}, {expression:"1"}, {url:"https://x.test"}, {kinds:["paint", "eval"]},
    {window_ms:30001}, {max_entries:0}, {focus_emulation:"yes"}, {trace_id:"t"}]) {
    assert.equal((await w.run(extra)).error, "InvalidRequest", JSON.stringify(extra));
  }
  assert.ok(!w.calls.some(([k]) => k === "executeScript"), "nothing was injected");
  const moved = await w.run({document:"D0"});
  assert.equal(moved.error, "DocumentChanged");
  assert.deepEqual(w.changes(), []);
});

// #13486: each observation has its own stop slot, so a second run on the tab or an early cancel cannot end the
//   wrong one.
test("each observation stops through its own slot", async () => {
  const page = pageContext();
  const a = page.ctx.TrustyTiming.pageTiming({kinds:["paint"], windowMs:30000, maxEntries:50, stopKey:"__trustyTimingStop_a"});
  const b = page.ctx.TrustyTiming.pageTiming({kinds:["paint"], windowMs:20, maxEntries:50, stopKey:"__trustyTimingStop_b"});
  await settle();
  page.ctx.TrustyTiming.pageTimingStop("__trustyTimingStop_a");
  assert.equal((await a).stopped, "cancelled");
  assert.equal((await b).stopped, null, "the other run was not stopped");
  assert.equal(page.ctx.__trustyTimingStop_a, undefined);
  assert.equal(page.ctx.__trustyTimingStop_b, undefined);
  // Two runs on one tab get distinct random keys, and a grant end stops each through its own key.
  const w = worker({hidden:false, timing:args => new Promise(done => setTimeout(() => done([{documentId:"D1",
    result:{ok:true, stopped:null, loaded_hidden:false, page:"https://app.example/x", truncated:{}}}]), args.windowMs ? 50 : 0))});
  const runs = [w.run({window_ms:30000}), w.run({window_ms:30000})];
  await settle();
  await w.ctx.TrustyTiming.cancelGrant("g-1");
  const replies = await Promise.all(runs);
  assert.ok(replies.every(r => r.ok && r.result.stopped === "cancelled"), JSON.stringify(replies));
  const keys = w.calls.filter(([k, f]) => k === "executeScript" && f === "pageTiming").map(([, , , a]) => a.stopKey);
  assert.equal(keys.length, 2);
  assert.notEqual(keys[0], keys[1]);
  assert.ok(keys.every(k => /^__trustyTimingStop_[0-9a-f]{32}$/.test(k)), JSON.stringify(keys));
  const stops = w.calls.filter(([k, f]) => k === "executeScript" && f === "pageTimingStop").map(([, , , a]) => a);
  assert.deepEqual([...stops].sort(), [...keys].sort());
});
