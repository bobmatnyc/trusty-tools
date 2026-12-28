// #12983: the user's Cancel on one tab (extension/cancel.js), on the shipped worker over the fake Chrome.
// Every timer of the fixture is fake and fires only when a test says so: an answer that arrives without one left
// at once, so well inside the 2 s the user is promised.
// Run: node --test crates/trusty-browser/tests/js/cancel.test.mjs
import assert from "node:assert/strict";
import test from "node:test";

import {READ, codeFixture, connectGrant, seedRow, settle} from "./fixture.mjs";

const ID = "jabfhcolknbbdajilgpficniedhcfahc";
const NEXT = "The user cancelled work on this tab, which also ends its extra request headers and its emulation. " +
  "Ask the user before you call browser_select for it again; " +
  "the first browser_select after a Cancel is refused with this text, a later one is not";
const STOPPED = {ok:false, error:"OutcomeUnknown", reason:"user_cancelled", site:"cancel", next:NEXT};
const METRICS = {css_width:800, css_height:600, device_pixel_ratio:2, scroll_x:0, scroll_y:40};
const forever = () => new Promise(() => {});
const EMULATE = {javascript:false, color_scheme:"dark", width:0, height:0};
const DEFAULTS = {javascript:true, color_scheme:null, width:0, height:0};
const KEEP_MS = 120000; // netcapture.js
const CAPTURE = {window_ms:60000, until:"window", include_bodies:false, url_filter:null, max_body_bytes:1000, reload:false};

// The user's click on the Cancel button of the banner in `tab`; `sender` changes who sends it.
const press = (f, tab, {at = {x:1, y:1}, sender = {}, more = {}} = {}) =>
  f.chrome.runtime.onMessage.fire({type:"trusty-cancel", ...at, ...more}, {id:ID, frameId:0, tab:{id:tab}, ...sender}, () => {});
const fireAll = async f => {
  for (let i = 0; i < 12; i++) {
    for (const [key, t] of [...f.timers]) { f.timers.delete(key); t.fn(); }
    await settle();
  }
};
// The answer of `pending` (which waits one more settle itself), or null while it has none; no fake timer fires meanwhile.
const soon = async pending => { for (let i = 0; i < 3; i++) await settle(); return Promise.race([pending, Promise.resolve(null)]); };
async function ready(options) {
  const f = await codeFixture(options);
  f.chrome.debugger.onDetach = {addListener(){}, removeListener(){}};
  f.chrome.tabs.getZoom = async () => 1;
  // As in Chrome, an injected function that returns a promise is awaited.
  const run = f.chrome.scripting.executeScript;
  f.chrome.scripting.executeScript = async props =>
    Promise.all((await run(props)).map(async hit => ({...hit, result:await hit.result})));
  const {grant} = await connectGrant(f);
  const ask = (op, fields = {}, tab = 7) => f.command(op, {grant, tab, ...fields});
  return {f, grant, ask};
}
// The first browser_select after a Cancel: refused, and the tab stays cancelled.
const told = async (ask, tab = 7) => {
  const {id, ...r} = await ask("page_tab", {}, tab);
  assert.deepEqual(r, {ok:false, error:"UserCancelled", tab, next:NEXT});
};
const doc = {document:"doc-7"}, clicked = {...doc, ref:"1.0", dialog:"dismiss"};
const at = {...doc, x:150, y:80, metrics:{...METRICS, zoom:1}, dialog:"dismiss"};
// Kind -> [op, fields, the hung stub].
const hangCdp = method => f => { f.tabs.get(7).hang = method; };
const hangFunc = name => f => { f.tabs.get(7).byFunc = {pageTarget:{ok:true, x:10, y:20},
  pageView:{ok:true, metrics:METRICS}, pageFocus:{ok:true}, [name]:forever}; };
const views = f => { f.tabs.get(7).byFunc = {pageView:{ok:true, metrics:METRICS}, pageFocus:{ok:true}}; };
const slow = f => { Object.assign(f.tabs.get(7), {slow:true, past:["https://a.test"], ahead:["https://a.test"]}); };
const KINDS = {
  "a trusted click":["page_click", clicked, hangCdp("Input.dispatchMouseEvent")],
  "a click at a point":["page_click_at", at, f => { views(f); hangCdp("Input.dispatchMouseEvent")(f); }],
  "typing at a point":["page_type_at", {...at, text:"x"}, f => { views(f); hangCdp("Input.insertText")(f); }],
  "a script click":["page_click", clicked, f => {
    hangFunc("pageScriptClick")(f);
    f.chrome.debugger.attach = async () => { throw new Error("Cannot access a chrome-extension:// URL"); };
  }],
  "typing":["page_type", {...doc, ref:"1.0", text:"x"}, hangFunc("pageKeys")],
  "a key":["page_press", {...doc, ref:"1.0", key:"a", modifiers:[]}, hangFunc("pageKeys")],
  "a select":["page_select", {...doc, ref:"1.0", value:"x"}, hangFunc("pageSelect")],
  "a text replacement":["page_replace_text", {...doc, ref:"1.0", find:"a", replace:"b", occurrence:null}, hangFunc("pageReplaceText")],
  "a drag":["page_drag", {...doc, ref:"1.0", target:"1.1"}, hangFunc("pageDrag")],
  "a hover":["page_hover", {...doc, ref:"1.0"}, hangFunc("pageHover")],
  "an upload":["page_upload", {...doc, ref:"1.0", files:[{name:"a", type:"", data:"AAAA"}]}, hangFunc("pageSetFiles")],
  "a scroll":["page_scroll", {...doc, to:"down", ref:null, wait_ms:5000}, hangFunc("pageScroll")],
  "a navigation":["page_navigate", {url:"https://a.test/next"}, slow],
  "back":["page_back", {}, slow],
  "forward":["page_forward", {}, slow],
  "a reload":["page_reload", {}, slow],
  "a screenshot":["page_screenshot", doc, f => { views(f); hangCdp("Page.captureScreenshot")(f); }],
  // #14415: the second request for a hidden tab's picture.
  "a screenshot of a hidden tab":["page_screenshot", doc,
    f => { views(f); f.tabs.get(7).visibility = "hidden"; hangCdp("Page.captureScreenshot")(f); }],
  "a read":["page_read", {...doc, ...READ}, hangFunc("pageInspect")],
  "a find":["page_find", {...doc, role:"button", name:null, text:null, within_ref:null, limit:5}, hangFunc("pageInspect")],
  "a read waiting for its frame":["page_read", {...doc, ...READ},
    f => { f.tabs.get(7).visibility = "hidden"; hangCdp("Page.captureScreenshot")(f); }],
  "a network capture":["page_capture_network", {...doc, ...CAPTURE}, () => {}],
  "a timing observation":["page_timing", {...doc, kinds:["paint"], window_ms:30000, max_entries:5, focus_emulation:false},
    hangFunc("pageTiming")],
  "an emulation":["page_emulate", EMULATE, hangCdp("Emulation.setEmulatedMedia")],
};
// What must never leave once the user pressed Cancel.
const ACTS = /^(Input\.|Page\.captureScreenshot|Page\.reload|Runtime\.)/;
const HELPERS = ["pageStop", "pageTimingStop"];

for (const [kind, [op, fields, hang]] of Object.entries(KINDS)) {
  test(`Cancel ends ${kind} at once, with an unknown outcome and nothing sent after it`, {timeout:20000}, async () => {
    const {f, grant, ask} = await ready();
    if (kind.startsWith("a read") || kind === "a find") {
      // The fixture answers pageInspect itself, so the hang sits in front of it.
      const run = f.chrome.scripting.executeScript;
      f.chrome.scripting.executeScript = props => props.func?.name === "pageInspect" ? forever() : run(props);
    }
    hang(f);
    const pending = ask(op, fields);
    assert.equal(await soon(pending), null, "the stub did not hang");
    await press(f, 7);
    const answer = await soon(pending);
    assert.ok(answer, "no answer without a timer");
    const {id, stage, ...rest} = answer;
    assert.deepEqual(rest, STOPPED);
    // Late answers of the page and every bound that runs out start nothing new.
    const sent = f.cdp.length, ran = f.ran.length;
    f.tabs.get(7).release?.();
    f.tabs.get(7).hang = null;
    await fireAll(f);
    assert.deepEqual(f.cdp.slice(sent).filter(c => ACTS.test(c.method)), []);
    assert.deepEqual(f.ran.slice(ran).filter(r => !HELPERS.includes(r.func)), []);
    const held = f.cdp.filter(c => c.tab === 7 && ["attach", "detach"].includes(c.method));
    assert.ok(held.filter(c => c.method === "attach").length <= held.filter(c => c.method === "detach").length, "still attached");
    // The next op is refused, another tab and the port go on, and a second browser_select frees the tab.
    const next = await ask("page_reload");
    assert.deepEqual([next.error, next.tab, next.next], ["UserCancelled", 7, NEXT]);
    assert.equal((await f.command("page_tab", {grant, tab:8})).ok, true);
    assert.equal(f.native.closed, false);
    f.tabs.get(7).slow = false;
    await told(ask);
    assert.equal((await ask("page_tab")).ok, true);
    assert.equal((await ask("page_reload")).ok, true);
  });
}

// Every op with a tab, with fields its frame check accepts.
const EVERY = {...Object.fromEntries(Object.values(KINDS).map(([op, fields]) => [op, fields])), page_downloads:{},
  page_close_tab:{}, page_switch:{},
  page_headers:{origin:"https://a.test", headers:[{name:"X-A", value:"v"}]}};
test("after a Cancel every op on the tab is refused and the user is named", async () => {
  const {f, grant, ask} = await ready();
  await press(f, 7);
  for (const [op, fields] of Object.entries(EVERY)) {
    const {id, ...r} = await ask(op, fields);
    assert.deepEqual(r, {ok:false, error:"UserCancelled", tab:7, next:NEXT}, op);
  }
  // The rest of a stopped capture is that capture, whose outcome is unknown.
  const {id, ...rest} = await ask("page_capture_fetch", {capture:"a".repeat(32), from:0, offset:0});
  assert.deepEqual(rest, STOPPED);
  assert.deepEqual(f.ran.filter(r => r.tab === 7), []);
  // Another tab, and the grant, are untouched.
  assert.equal((await f.command("page_read", {grant, tab:8, document:"doc-8", ...READ})).ok, true);
  assert.equal(f.native.closed, false);
  assert.ok(f.table()[grant]);
});

test("the broker's own reset and clear still run on a cancelled tab", async () => {
  const {f, ask} = await ready();
  await press(f, 7);
  // The result names the state, so the broker can refuse the agent's own call.
  assert.deepEqual((await ask("page_emulate", DEFAULTS)).result, {...DEFAULTS, user_cancelled:NEXT});
  assert.deepEqual((await ask("page_headers", {origin:null, headers:[]})).result, {active:0, user_cancelled:NEXT});
  assert.equal((await ask("page_reload")).error, "UserCancelled", "a clear ended the state");
});

test("select, a closed tab and a lost link each end the cancelled state", async () => {
  const ends = {
    select:async ({ask}) => { await told(ask); await ask("page_tab"); },
    link:async ({f}) => { await f.native.onDisconnect.fire(); f.ctx.setTimeout = () => 0; },
    closed:({f}) => f.chrome.tabs.onRemoved?.fire(7) ?? f.ctx.TrustyCancel.closed(7),
  };
  for (const [name, end] of Object.entries(ends)) {
    const all = await ready();
    await press(all.f, 7);
    assert.equal(all.f.ctx.TrustyCancel.blocked(7), true);
    await end(all);
    await settle();
    assert.equal(all.f.ctx.TrustyCancel.blocked(7), false, name);
  }
});

test("the rule that ends a cancelled tab is one switch and its text follows it", async () => {
  const from = "const SELECT_ENDS_CANCEL = true;";
  let hits = 0;
  const {f, grant, ask} = await ready({patch:(file, text) => {
    if (file !== "cancel.js") return text;
    hits += text.split(from).length - 1;
    return text.replace(from, "const SELECT_ENDS_CANCEL = false;");
  }});
  assert.equal(hits, 1);
  await press(f, 7);
  for (let i = 0; i < 4; i++) {
    const select = await ask("page_tab");
    assert.equal(select.error, "UserCancelled", String(i));
    assert.match(select.next, /Only the user can release the tab/);
    assert.doesNotMatch(select.next, /before you call browser_select/);
  }
  assert.equal((await ask("page_reload")).error, "UserCancelled");
  assert.equal((await f.command("page_tab", {grant, tab:8})).ok, true);
  // Closing the tab still ends it. The shipped setting is every kind's test above.
  f.ctx.TrustyCancel.closed(7);
  assert.equal((await ask("page_tab")).ok, true);
});

test("a Cancel while browser_select runs is not lost", async () => {
  const {f, ask} = await ready();
  await press(f, 7);
  await told(ask);
  const run = f.chrome.scripting.executeScript;
  let hold = true;
  f.chrome.scripting.executeScript = props => hold ? forever() : run(props);
  const pending = ask("page_tab");
  assert.equal(await soon(pending), null);
  await press(f, 7);
  assert.equal((await pending).reason, "user_cancelled");
  hold = false;
  assert.equal((await ask("page_reload")).error, "UserCancelled");
  await told(ask);
  assert.equal((await ask("page_tab")).ok, true);
});

// #12983: the broker ends an op on an expired or released lease itself, so the select is all the worker sees of it.
test("the first browser_select after each Cancel is refused and the next one ends the state", async () => {
  const {f, grant, ask} = await ready();
  const other = seedRow(f, "g-other");
  const select = by => f.command("page_tab", {grant:by, tab:7});
  // Cancelled while idle; whichever session asks next hears it, once for the tab.
  for (const [first, second] of [[grant, grant], [other, other], [other, grant]]) {
    await press(f, 7);
    const {id, ...refused} = await select(first);
    assert.deepEqual(refused, {ok:false, error:"UserCancelled", tab:7, next:NEXT});
    assert.equal(f.ctx.TrustyCancel.blocked(7), true);
    assert.equal((await select(second)).ok, true);
    assert.equal(f.ctx.TrustyCancel.blocked(7), false);
  }
  // Neither another op's refusal nor the broker's own reset and clear count as told; a second Cancel starts again.
  await press(f, 7);
  assert.equal((await ask("page_reload")).error, "UserCancelled");
  await ask("page_emulate", DEFAULTS);
  await ask("page_headers", {origin:null, headers:[]});
  await told(ask);
  await press(f, 7);
  await told(ask);
  assert.equal((await ask("page_tab")).ok, true);
  assert.equal((await ask("page_reload")).ok, true);
});

test("only the banner of the tab itself cancels it", async () => {
  const {f} = await ready();
  const blocked = tab => f.ctx.TrustyCancel.blocked(tab);
  await press(f, 7, {sender:{id:"another-extension"}});
  await press(f, 7, {sender:{frameId:3}});
  await press(f, 7, {sender:{tab:undefined}});
  assert.equal(blocked(7), false);
  // The tab is the sender's, whatever the message says.
  await press(f, 8, {more:{tab:7, tabId:7}});
  assert.deepEqual([blocked(7), blocked(8)], [false, true]);
});

test("a Cancel with nothing under way blocks the tab and takes the banner away", async () => {
  const {f, ask} = await ready();
  await ask("page_read", {...doc, ...READ});
  await press(f, 7);
  await settle();
  assert.equal(f.marks.at(-1).action, "clear");
  await ask("page_reload");
  await settle();
  assert.equal(f.marks.at(-1).action, "clear", "a refused op drew the banner again");
});

test("a Cancel while the banner is drawn stops the op before it runs", async () => {
  const {f, ask} = await ready();
  const send = f.chrome.tabs.sendMessage;
  let show;
  f.chrome.tabs.sendMessage = async (...a) => {
    if (a[1].action === "show") await new Promise(done => { show = done; });
    return send(...a);
  };
  const pending = ask("page_type", {...doc, ref:"1.0", text:"x"});
  await settle();
  await press(f, 7);
  assert.equal((await soon(pending)).reason, "user_cancelled");
  show();
  await settle();
  assert.deepEqual(f.ran, []);
  assert.equal(f.marks.at(-1).action, "clear", "the late banner stayed");
});

test("Cancel resets the tab's emulation, also when the page never answers", async () => {
  for (const hung of [false, true]) {
    const {f, ask} = await ready();
    assert.equal((await ask("page_emulate", EMULATE)).ok, true);
    assert.equal(f.cdp.at(-1).method === "detach", false);
    if (hung) f.tabs.get(7).hang = "Emulation.setScriptExecutionDisabled";
    const from = f.cdp.length;
    await press(f, 7);
    await settle();
    if (hung) await fireAll(f);
    const [first] = f.cdp.slice(from);
    assert.deepEqual([first.method, first.params.value], ["Emulation.setScriptExecutionDisabled", false]);
    assert.equal(f.cdp.at(-1).method, "detach", `hung: ${hung}`);
  }
});

test("an emulation whose turn comes after the Cancel does not stay", async () => {
  const {f, ask} = await ready();
  const attach = f.chrome.debugger.attach;
  let go;
  f.chrome.debugger.attach = async t => { await new Promise(done => { go = done; }); return attach(t); };
  const pending = ask("page_emulate", EMULATE);
  assert.equal(await soon(pending), null);
  await press(f, 7);
  assert.equal((await soon(pending)).reason, "user_cancelled");
  go();
  await settle();
  assert.equal(f.cdp.at(-1).method, "detach");
  assert.equal(f.ctx.TrustyEmulation.held(7), false);
});

test("a cancelled navigation stops loading", async () => {
  const {f, ask} = await ready();
  slow(f);
  const pending = ask("page_navigate", {url:"https://a.test/next"});
  assert.equal(await soon(pending), null);
  await press(f, 7);
  assert.equal((await soon(pending)).reason, "user_cancelled");
  assert.ok(f.ran.some(r => r.func === "pageStop"));
  assert.ok(f.cdp.some(c => c.method === "Page.stopLoading"), "the uncommitted load goes on");
  assert.equal(f.cdp.at(-1).method, "detach");
});

test("a finished capture's entries go with the Cancel", async () => {
  const {f} = await ready();
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === "Target.setAutoAttach" && params.autoAttach) f.chrome.debugger.onEvent.fire(target, "Network.requestWillBeSent",
      {requestId:"r1", timestamp:10, type:"XHR", request:{url:"https://a.test/x", method:"GET", headers:{}}});
    return send(target, method, params);
  };
  // The worker keeps what a capture holds under one timer, which it clears when it drops the entries.
  const kept = async tab => {
    const before = new Set(f.timers.keys());
    const r = await f.command("page_capture_network", {grant:seedRow(f, "g-" + tab), tab, document:"doc-" + tab, ...CAPTURE,
      window_ms:0});
    assert.equal(r.ok, true, JSON.stringify(r));
    const [key] = [...f.timers].find(([k, t]) => !before.has(k) && t.ms === KEEP_MS);
    return key;
  };
  const [mine, other] = [await kept(7), await kept(8)];
  await press(f, 7);
  assert.deepEqual([f.timers.has(mine), f.timers.has(other)], [false, true]);
});

test("Cancel in one tab leaves the command of another tab and session running", async () => {
  const {f, ask} = await ready();
  const other = seedRow(f, "g-other");
  f.tabs.get(8).byFunc = {pageScroll:forever};
  let done;
  f.tabs.get(8).byFunc.pageScroll = () => new Promise(r => { done = r; });
  const mine = f.command("page_scroll", {grant:other, tab:8, document:"doc-8", to:"down", ref:null, wait_ms:5000});
  assert.equal(await soon(mine), null);
  await press(f, 7);
  assert.equal(await soon(mine), null, "the other tab's command ended");
  done({ok:true, view:{}});
  assert.equal((await mine).ok, true);
  assert.equal((await ask("page_reload")).error, "UserCancelled");
});

test("a click whose debugger comes after the Cancel sends nothing", async () => {
  const {f, ask} = await ready();
  const attach = f.chrome.debugger.attach;
  let go;
  f.chrome.debugger.attach = async t => { await new Promise(done => { go = done; }); return attach(t); };
  const pending = ask("page_click", clicked);
  assert.equal(await soon(pending), null);
  await press(f, 7);
  assert.equal((await soon(pending)).reason, "user_cancelled");
  go();
  await settle();
  assert.deepEqual(f.cdp.map(c => c.method), ["attach", "detach"]);
});

// #14448: after its own attach a command reads the page size again every 25 ms until it holds.
test("a Cancel while the page size settles ends the reads and sends nothing", async () => {
  const resized = {...at, metrics:{...at.metrics, css_height:500}};
  for (const [op, fields] of [["page_screenshot", doc], ["page_click_at", resized]]) {
    const {f, ask} = await ready();
    views(f);
    f.clock.manual = true;
    const step = async () => {
      const [key, t] = [...f.timers].find(([, t]) => t.ms === 25) ?? [];
      if (t) { f.timers.delete(key); t.fn(); }
      await settle();
      return Boolean(t);
    };
    const pending = ask(op, fields);
    assert.equal(await soon(pending), null, op);
    assert.equal(await step(), true, op + " does not wait for the page size");
    await press(f, 7);
    assert.equal((await soon(pending)).reason, "user_cancelled", op);
    const ran = f.ran.length;
    while (await step());
    assert.deepEqual(f.ran.slice(ran), [], op);
    assert.deepEqual(f.cdp.filter(c => ACTS.test(c.method)), [], op);
    assert.equal(f.cdp.at(-1).method, "detach", op);
  }
});

// #14415: a hidden tab's picture or frame is asked for a second time after 300 ms.
test("a Cancel ends a hidden tab's picture or frame at once, before or after the second request", async () => {
  for (const [op, fields] of [["page_screenshot", doc], ["page_read", {...doc, ...READ}]]) for (const asked of [1, 2]) {
    const {f, ask} = await ready();
    views(f);
    Object.assign(f.tabs.get(7), {visibility:"hidden", hang:"Page.captureScreenshot"});
    const why = `${op}, ${asked} asked`, frames = () => f.cdp.filter(c => c.method === "Page.captureScreenshot").length;
    const pending = ask(op, fields);
    assert.equal(await soon(pending), null, why);
    if (asked === 2) {
      const [key, t] = [...f.timers].find(([, t]) => t.ms === 300);
      f.timers.delete(key);
      t.fn();
      await settle();
    }
    assert.equal(frames(), asked, why);
    await press(f, 7);
    assert.equal((await soon(pending)).reason, "user_cancelled", why);
    // Without a timer: the debugger is free and no second request is planned.
    assert.equal(f.cdp.at(-1).method, "detach", why);
    assert.equal([...f.timers.values()].some(t => t.ms === 300), false, why);
    await fireAll(f);
    assert.equal(frames(), asked, why);
  }
});

test("a hidden tab's read whose debugger comes after the Cancel asks for no frame", async () => {
  const {f, ask} = await ready();
  f.tabs.get(7).visibility = "hidden";
  const attach = f.chrome.debugger.attach;
  let go;
  f.chrome.debugger.attach = async t => { await new Promise(done => { go = done; }); return attach(t); };
  const pending = ask("page_read", {...doc, ...READ});
  assert.equal(await soon(pending), null);
  await press(f, 7);
  assert.equal((await soon(pending)).reason, "user_cancelled");
  go();
  await settle();
  await fireAll(f);
  assert.deepEqual(f.cdp.map(c => c.method), ["attach", "detach"]);
});

// #14415: a screenshot Chrome refused looks at the tab again to name why.
test("a Cancel while a failed screenshot is being named sends no script", async () => {
  const {f, ask} = await ready();
  views(f);
  const send = f.chrome.debugger.sendCommand, get = f.chrome.tabs.get, run = f.chrome.scripting.executeScript;
  const scripts = [];
  let failed = false, go;
  f.chrome.scripting.executeScript = props => { scripts.push(props.func?.name); return run(props); };
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    if (method !== "Page.captureScreenshot") return send(target, method, params);
    failed = true;
    throw new Error("Unable to capture screenshot");
  };
  f.chrome.tabs.get = async tab => { if (failed) await new Promise(done => { go = done; }); return get(tab); };
  const pending = ask("page_screenshot", doc);
  assert.equal(await soon(pending), null);
  assert.ok(go, "the failure was not looked at");
  await press(f, 7);
  assert.equal((await soon(pending)).reason, "user_cancelled");
  const sent = scripts.length;
  go();
  await settle();
  assert.deepEqual(scripts.slice(sent), []);
});

// #13580: the outcome of the worker's own capture; the command itself answers the Cancel before that.
function captureEnd(f) {
  const seen = {}, netcap = f.ctx.TrustyNetCapture, capture = netcap.capture;
  netcap.capture = (...args) => {
    const work = capture(...args);
    work.then(() => { seen.done = "ok"; }, error => { seen.done = error.fields?.reason ?? error.message; });
    return work;
  };
  return seen;
}
// The user hands the tab back; a click, which needs the debugger's turn, then runs without waiting for a timer.
async function worksAgain(f, ask, why) {
  await told(ask);
  assert.equal((await ask("page_tab")).ok, true, why);
  const click = await soon(ask("page_click", clicked));
  assert.equal(click?.ok, true, `${why}: ${JSON.stringify(click)}`);
  assert.equal(f.cdp.at(-1).method, "detach", why);
}

test("a capture cancelled before its reload never reloads the page and ends", async () => {
  // Every way to the page, in order. A reload counts whichever way it is sent (#14546).
  const start = async () => {
    const all = await ready(), {f} = all, log = [];
    const send = f.chrome.debugger.sendCommand, run = f.chrome.scripting.executeScript;
    f.chrome.debugger.sendCommand = (target, method, params) => { log.push(method); return send(target, method, params); };
    f.chrome.scripting.executeScript = props => { log.push(/reload/.test(props.func) ? "script reload" : "script"); return run(props); };
    for (const name of ["reload", "update"]) {
      const call = f.chrome.tabs[name];
      f.chrome.tabs[name] = (...args) => { log.push("tabs." + name); return call(...args); };
    }
    return {...all, log, seen:captureEnd(f), pending:() => all.ask("page_capture_network", {...doc, ...CAPTURE, reload:true})};
  };
  const reloads = log => log.findIndex(m => /^(Page\.(reload|navigate)|Runtime\.|tabs\.|script reload)/.test(m));
  // Without a Cancel the page is reloaded; every command before that is a moment to press Cancel in.
  const plainRun = await start();
  assert.equal(await soon(plainRun.pending()), null);
  const at = reloads(plainRun.log), before = plainRun.log.slice(0, at).filter(m => m !== "script");
  assert.ok(at >= 0 && before.length > 0, "the capture reloads nothing: " + plainRun.log);
  for (const method of new Set(before)) {
    const {f, ask, log, seen, pending} = await start(), tab = f.tabs.get(7);
    tab.hang = method;
    const answer = pending();
    assert.equal(await soon(answer), null, method);
    assert.equal(log.at(-1), method, "the capture does not wait there");
    await press(f, 7);
    assert.equal((await soon(answer)).reason, "user_cancelled", method);
    tab.hang = null;
    tab.release();
    await settle();
    await fireAll(f);
    assert.equal(reloads(log), -1, `${method}: the page was reloaded: ${log}`);
    assert.equal(seen.done, "capture_cancelled", method);
    await worksAgain(f, ask, method);
  }
});

test("a capture cancelled while it waits for its turn is refused and gives the turn back", async () => {
  const {f, ask} = await ready(), seen = captureEnd(f);
  // Another user of the tab's debugger holds the turn.
  const turn = await f.ctx.TrustyEmulation.claim(7);
  const pending = ask("page_capture_network", {...doc, ...CAPTURE});
  assert.equal(await soon(pending), null);
  assert.deepEqual([f.cdp.map(c => c.method), seen.done], [["attach"], undefined], "the capture did not wait");
  await press(f, 7);
  assert.equal((await soon(pending)).reason, "user_cancelled");
  await turn.release(turn.own);
  await settle();
  // Refused at its turn: it recorded nothing and let go of the debugger, with no timer.
  assert.equal(seen.done, "capture_cancelled");
  assert.deepEqual(f.cdp.map(c => c.method), ["attach", "detach", "attach", "detach"]);
  await worksAgain(f, ask, "after the refusal");
});

// #14546: the reset's wait, the stop of the load and the detach come one after the other before the turn is free.
test("a command that comes as a grant ends during a reload gets its turn", async () => {
  for (const headers of [false, true]) {
    const {f, grant, ask} = await ready(), other = seedRow(f, "g-other"), why = `headers: ${headers}`;
    f.clock.manual = true;
    // Chrome refuses a second attach, and answers no command from the reload until the tab is detached.
    const {attach, detach, sendCommand} = f.chrome.debugger;
    let attached = false, dead = false;
    f.chrome.debugger.attach = async t => {
      if (attached) throw new Error("Another debugger is already attached to the tab with id: 7.");
      attached = true;
      return attach(t);
    };
    f.chrome.debugger.detach = async t => { attached = dead = false; return detach(t); };
    f.chrome.debugger.sendCommand = (t, method, params) => {
      dead ||= method === "Page.reload";
      const answer = sendCommand(t, method, params);
      return dead ? forever() : answer;
    };
    assert.equal((await ask("page_emulate", EMULATE)).ok, true, why);
    if (headers) await f.ctx.TrustyEmulation.holdForHeaders(7);
    void ask("page_capture_network", {...doc, ...CAPTURE, reload:true});
    await settle();
    assert.equal(dead, true, why + ": no reload was sent");
    const from = f.clock.now;
    void f.command("grant_end", {grant, reason:"revoked", last:false});
    if (headers) void f.ctx.TrustyEmulation.releaseHeaders(7);
    let reply = null;
    void f.command("page_click", {grant:other, tab:7, ...clicked}).then(r => { reply = r; });
    // One timer at a time, each at its moment; `command` waits one settle after the answer.
    for (await settle(), await settle(); !reply && f.clock.now - from < 10000; await settle(), await settle()) {
      const [key, next] = [...f.timers].reduce((a, b) => b[1].at < a[1].at ? b : a);
      f.timers.delete(key);
      f.clock.now = Math.max(f.clock.now, next.at);
      next.fn();
    }
    assert.equal(reply?.ok, true, `${why}: ${JSON.stringify(reply)}`);
    assert.ok(f.clock.now - from < 2000, `${why}: ${f.clock.now - from} ms`);
  }
});
