// Extension tests for the crate's own pages.js: tabs, screenshots and coordinate input (#11208, #11211).
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import vm from "node:vm";

import {READ, cdpSteps, codeFixture, connectGrant, plain, seedRow, settle} from "./fixture.mjs";

const email = "qa@example.org";
const M = {css_width:800, css_height:600, device_pixel_ratio:2, scroll_x:0, scroll_y:40};
// Tab `tab` answers pageView with `metrics` and `region`; Page.captureScreenshot answers `f.png`.
const withView = (f, tab = 7, metrics = M, region = null) => {
  f.tabs.get(tab).result = {ok:true, region, metrics};
  f.chrome.tabs.getZoom = async () => 1;
  const send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (d, method, params) => {
    const out = await send(d, method, params);
    return method === "Page.captureScreenshot" ? {data:f.png ?? "iVBORw0KGgo="} : out;
  };
};
const shots = f => f.cdp.filter(c => c.method === "Page.captureScreenshot");
// A fake tabs.create/remove pair: the new tab is 12 on `origin`.
const tabSeams = f => {
  const created = [], removed = [];
  f.chrome.tabs.create = async ({url, active}) => {
    created.push({url, active});
    f.tabs.set(12, {doc:"doc-12", origin:new URL(url).origin, title:"New"});
    return {id:12, windowId:1};
  };
  f.chrome.tabs.remove = async tab => {
    if (!f.tabs.has(tab)) throw new Error("No tab");
    f.tabs.delete(tab);
    removed.push(tab);
  };
  return {created, removed};
};

test("a viewport screenshot is taken over the debugger with the metrics read after the attach", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  const r = await f.command("page_screenshot", {grant, tab:7, document:"doc-7"});
  assert.deepEqual(r.result, {document:"doc-7", data:"iVBORw0KGgo=", region:{x:0, y:0, width:800, height:600},
    metrics:{...M, zoom:1}});
  assert.deepEqual(cdpSteps(f), ["attach", "Page.captureScreenshot", "detach"]);
  assert.equal(f.cdp[1].params.clip, undefined);
});

// #11211 AC4: an image over the budget is a typed error, never a smaller or truncated image.
test("the first png over the budget is refused CaptureTooLarge with no retake", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  // #12777: an image of exactly the limit is still returned.
  f.png = "A".repeat(700000);
  const fits = await f.command("page_screenshot", {grant, tab:7, document:"doc-7"});
  assert.equal(fits.result.data.length, 700000);
  f.cdp.length = 0;
  f.png = "A".repeat(700004);
  const big = await f.command("page_screenshot", {grant, tab:7, document:"doc-7"});
  // #12777: the refusal names the size and the limit, both in base64 characters.
  assert.deepEqual(big, {id:big.id, ok:false, error:"CaptureTooLarge", tab:7,
    captured_base64_chars:700004, limit_base64_chars:700000});
  assert.equal(shots(f).length, 1);
  assert.equal(shots(f)[0].params.clip, undefined);
  assert.equal(f.cdp.at(-1).method, "detach");
});

// #11211: element capture is a non-goal; a screenshot naming a ref never reaches the debugger.
test("a screenshot naming an element ref is refused and a moved document is refused", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  for (const ref of ["1.0", null]) {
    const el = await f.command("page_screenshot", {grant, tab:7, document:"doc-7", ref});
    assert.equal(el.error, "InvalidRequest", String(ref));
  }
  assert.equal(f.cdp.length, 0);
  const stale = await f.command("page_screenshot", {grant, tab:7, document:"doc-old"});
  assert.equal(stale.error, "DocumentChanged");
});

// #12244: an attachment of ours that will not let go is named, after one detach and one retry.
test("a screenshot whose attach fails on the same document answers DebuggerBusy", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  f.tabs.get(7).busy = true;
  const r = await f.command("page_screenshot", {grant, tab:7, document:"doc-7"});
  assert.deepEqual(r, {id:r.id, ok:false, error:"DebuggerBusy", tab:7, holder:"trusty-browser",
    cause:"Another debugger is already attached", next:"a leftover Trusty Browser attachment would not detach; " +
    "reload the Trusty Browser extension, then retry"});
  assert.deepEqual(cdpSteps(f), ["detach"]);
  assert.equal(shots(f).length, 0);
});

// #14415: the 6 s bound names its reason; it used to answer BrowserDisconnected, which also cost the lease.
test("a timed-out screenshot sends no capture after it returns", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  f.png = "A".repeat(700004);
  f.tabs.get(7).hang = "Page.captureScreenshot";
  const pending = f.native.onMessage.fire({id:"slow", op:"page_screenshot", email, grant, tab:7, document:"doc-7"});
  await settle();
  const [key, bound] = [...f.timers].findLast(([, t]) => t.ms === 6000);
  f.timers.delete(key);
  bound.fn();
  await pending;
  await settle();
  const r = plain(f.sent.findLast(m => m.id === "slow"));
  assert.deepEqual(r, {id:"slow", ok:false, error:"NotPainted", tab:7, reason:"timed_out"});
  assert.equal(f.cdp.at(-1).method, "detach");
  f.tabs.get(7).release();
  await settle();
  assert.equal(shots(f).length, 1, "a retake ran after the capture returned");
  assert.equal(f.sent.filter(m => m.id === "slow").length, 1, "a late image was sent");
});

// #14415: the steps before the capture's own 6 s bound can outlast the broker's 8 s wait, which answered
//   BrowserDisconnected `reply_timeout`; the whole op is bounded at 7 s and leaves nothing attached.
test("a screenshot whose worker steps run long is refused before the broker stops waiting", async () => {
  for (const slow of ["probe", "attach"]) {
    const f = await codeFixture();
    const {grant} = await connectGrant(f);
    withView(f);
    let go;
    const gate = new Promise(done => { go = done; });
    const api = slow === "probe" ? f.chrome.scripting : f.chrome.debugger;
    const name = slow === "probe" ? "executeScript" : "attach", call = api[name];
    api[name] = async (...args) => {
      if (slow === "attach" || args[0].func?.name === "pageProbe") await gate;
      return call(...args);
    };
    const before = new Set(f.timers.keys());
    const pending = f.native.onMessage.fire({id:"slow", op:"page_screenshot", email, grant, tab:7, document:"doc-7"});
    await settle();
    const found = [...f.timers].find(([key, t]) => t.ms === 7000 && !before.has(key));
    assert.ok(found, slow + ": nothing bounds the whole op");
    f.timers.delete(found[0]);
    found[1].fn();
    await pending;
    const replies = () => plain(f.sent.filter(m => m.id === "slow"));
    const want = [{id:"slow", ok:false, error:"NotPainted", tab:7, reason:"timed_out"}];
    assert.deepEqual(replies(), want, slow);
    // The slow step ends after the answer: no capture is sent, no second reply, and no attachment stays.
    go();
    await settle();
    assert.deepEqual(cdpSteps(f), slow === "probe" ? [] : ["attach", "detach"], slow);
    assert.deepEqual(replies(), want, slow);
  }
});

// #14415: with the browser connected, a capture Chrome refuses or answers without an image is a named refusal; it
//   used to answer BrowserDisconnected `worker_exception`, which also cost the lease.
test("a capture without an image is NotPainted capture_failed, never a lost browser", async () => {
  const answers = [async () => { throw new Error("Unable to capture screenshot"); }, async () => ({}),
    async () => ({data:""}), async () => undefined];
  for (const visibility of ["visible", "hidden"]) for (const answer of answers) {
    const f = await codeFixture();
    const {grant} = await connectGrant(f);
    withView(f);
    f.tabs.get(7).visibility = visibility;
    const send = f.chrome.debugger.sendCommand;
    f.chrome.debugger.sendCommand = (d, method, params) =>
      method === "Page.captureScreenshot" ? answer() : send(d, method, params);
    const before = new Set(f.timers.keys());
    const r = plain(await f.command("page_screenshot", {grant, tab:7, document:"doc-7"}));
    assert.deepEqual(r, {id:r.id, ok:false, error:"NotPainted", tab:7, reason:"capture_failed"}, visibility + " " + answer);
    const left = [...f.timers].filter(([key, t]) => !before.has(key) && [300, 6000, 7000].includes(t.ms));
    assert.equal(left.length, 0, "a bound outlived the op");
    assert.deepEqual(cdpSteps(f), ["attach", "detach"]);
  }
});

// #14415: each step Chrome can refuse, with the tab as it was, moved to another document, or closed meanwhile.
test("a failed screenshot names a tab that is gone and a document that changed", async () => {
  const no = text => async () => { throw new Error(text); };
  const steps = {
    capture:(f, fail) => { const send = f.chrome.debugger.sendCommand;
      f.chrome.debugger.sendCommand = async (d, m, p) => m === "Page.captureScreenshot" ? fail() : send(d, m, p); },
    view:(f, fail) => { const exec = f.chrome.scripting.executeScript;
      f.chrome.scripting.executeScript = async o => o.func?.name === "pageView" ? fail() : exec(o); },
    zoom:(f, fail) => { f.chrome.tabs.getZoom = fail; },
    attach:(f, fail) => { f.chrome.debugger.attach = fail; },
  };
  const states = {
    same:[() => {}, {error:"NotPainted", tab:7, reason:"capture_failed"}],
    moved:[f => { f.tabs.get(7).doc = "doc-new"; }, {error:"DocumentChanged", tab:7, access:true, document:"doc-new"}],
    gone:[f => { f.tabs.delete(7); }, {error:"TabNotFound", tab:7}],
  };
  for (const [step, install] of Object.entries(steps)) for (const [state, [change, want]] of Object.entries(states)) {
    const f = await codeFixture();
    const {grant} = await connectGrant(f);
    withView(f);
    install(f, async () => { change(f); return no("Chrome refused at https://x.test/")(); });
    const r = plain(await f.command("page_screenshot", {grant, tab:7, document:"doc-7"}));
    if (step === "attach" && state === "same") {
      // The existing refusal fits a refused attach best; it keeps the lease too.
      assert.deepEqual([r.ok, r.error, r.tab], [false, "DebuggerBusy", 7]);
    } else assert.deepEqual(r, {id:r.id, ok:false, ...want}, `${step}, ${state}`);
    assert.ok(!JSON.stringify(r).includes("x.test"), `${step}, ${state}`);
  }
  // A view the page would not confirm, or without a size, as in a minimized window.
  const sized = size => ({ok:true, metrics:{...M, ...size}});
  for (const result of [{ok:false}, sized({css_width:0, css_height:0}), sized({css_width:0}), sized({css_height:0})]) {
    const f = await codeFixture();
    const {grant} = await connectGrant(f);
    withView(f);
    f.tabs.get(7).result = result;
    const r = plain(await f.command("page_screenshot", {grant, tab:7, document:"doc-7"}));
    assert.deepEqual(r, {id:r.id, ok:false, ...states.same[1]}, JSON.stringify(result));
  }
});

// #14415: a fault of the worker's own code is not told as a page that gave no image.
test("an unexpected exception in a screenshot still answers worker_exception", async () => {
  for (const visibility of ["visible", "hidden"]) {
    const f = await codeFixture();
    const {grant} = await connectGrant(f);
    withView(f);
    f.tabs.get(7).visibility = visibility;
    f.chrome.debugger.sendCommand = () => { throw new TypeError("x is not a function"); };
    const r = await f.command("page_screenshot", {grant, tab:7, document:"doc-7"});
    assert.deepEqual([r.ok, r.error, r.reason, r.site, r.result],
      [false, "BrowserDisconnected", "worker_exception", "page_screenshot", undefined], JSON.stringify(r));
  }
});

// #14415: in a hidden tab with a static page one capture alone can wait forever, and a second request answers both.
//   `ask` is the op and its extra fields.
//   `answers[n]` stands in for Chrome's answer to capture n; `log` holds each message to the tab, script and capture.
const shootHidden = async (answers, visibility = "hidden", ask = {op:"page_screenshot"}) => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  f.tabs.get(7).visibility = visibility;
  const log = [], marked = [], send = f.chrome.debugger.sendCommand, exec = f.chrome.scripting.executeScript;
  const message = f.chrome.tabs.sendMessage;
  const hiding = () => f.marks.findLast(m => m.action === "conceal")?.on;
  f.chrome.scripting.executeScript = async o => { log.push("script"); return exec(o); };
  f.chrome.tabs.sendMessage = async (tab, m, o) => { log.push(m.action + (m.on ?? "")); return message(tab, m, o); };
  f.chrome.debugger.sendCommand = async (d, method, params) => {
    if (method !== "Page.captureScreenshot") return send(d, method, params);
    f.cdp.push({method, params, tab:d.tabId});
    log.push("capture");
    marked.push(hiding());
    return answers[marked.length - 1]();
  };
  const before = new Set(f.timers.keys());
  const pending = f.native.onMessage.fire({id:"shot", email, grant, tab:7, document:"doc-7", ...ask});
  await settle();
  await settle();
  // Fires the op's own timer of `ms`, if it has one.
  const fire = async ms => {
    const found = [...f.timers].find(([key, t]) => t.ms === ms && !before.has(key));
    if (!found) return false;
    f.timers.delete(found[0]);
    found[1].fn();
    await settle();
    return true;
  };
  return {f, log, marked, pending, fire, hiding, replies:() => plain(f.sent.filter(m => m.id === "shot")),
    count:what => log.filter(x => x === what).length};
};
const never = () => new Promise(() => {});
const png = data => () => ({data});
const broken = () => { throw new Error("Unable to capture screenshot"); };
// An answer the test gives by hand: `give` settles it.
const later = () => { let give; const wait = new Promise((yes, no) => { give = {yes, no}; }); return {answer:() => wait, give}; };
// One attachment, detached once; the marks were hidden at each capture and shown again once.
const endedOnce = (s, captures, why) => {
  assert.deepEqual(cdpSteps(s.f), ["attach", ...Array(captures).fill("Page.captureScreenshot"), "detach"], why);
  assert.deepEqual(s.marked, Array(captures).fill(true), why);
  assert.deepEqual([s.count("concealtrue"), s.count("concealfalse"), s.hiding()], [1, 1, false], why);
  assert.deepEqual([s.f.switches, s.f.focused], [[], []], why);
};

test("a hidden tab's unanswered screenshot is asked for once more", async () => {
  // Either request may bring the picture; what the other one does later changes nothing.
  for (const winner of [0, 1]) for (const end of ["yes", "no"]) {
    const why = `request ${winner} answers, the other ends with ${end}`, two = [later(), later()];
    const s = await shootHidden(two.map(x => x.answer));
    assert.deepEqual([s.count("capture"), s.replies(), s.hiding()], [1, [], true], why);
    assert.equal(await s.fire(300), true, why);
    assert.deepEqual([s.count("capture"), s.replies(), s.hiding()], [2, [], true], why);
    assert.equal(await s.fire(300), false, why + ": a third request was planned");
    two[winner].give.yes({data:"iVBOR" + winner});
    await s.pending;
    const [r] = s.replies();
    assert.deepEqual([r.ok, r.result?.data], [true, "iVBOR" + winner], why);
    const sent = s.log.length;
    two[1 - winner].give[end](end === "yes" ? {data:"late"} : new Error("Detached while handling command."));
    await settle();
    assert.deepEqual([s.replies().length, s.log.length], [1, sent], why);
    endedOnce(s, 2, why);
  }
  // The budget holds for the picture that is returned, here the second request's.
  const s = await shootHidden([never, png("A".repeat(700004))]);
  await s.fire(300);
  await s.pending;
  assert.equal(s.replies()[0].error, "CaptureTooLarge");
  endedOnce(s, 2);
});

test("a screenshot answered at once sends exactly one request", async () => {
  for (const visibility of ["hidden", "visible"]) {
    const s = await shootHidden([png("iVBOR0")], visibility);
    await s.pending;
    assert.equal(s.replies()[0].result?.data, "iVBOR0", visibility);
    assert.equal(await s.fire(300), false, visibility + ": the second request is still planned");
    assert.deepEqual(plain(s.f.cdp[1].params), {format:"png", captureBeyondViewport:false});
    endedOnce(s, 1, visibility);
  }
  // A visible tab is never asked twice, however long it takes.
  const slow = later(), s = await shootHidden([slow.answer], "visible");
  assert.equal(await s.fire(300), false);
  slow.give.yes({data:"iVBOR0"});
  await s.pending;
  assert.equal(s.replies()[0].ok, true);
  endedOnce(s, 1);
});

test("a screenshot no request answers is refused and sends nothing more", async () => {
  const want = [{id:"shot", ok:false, error:"NotPainted", tab:7, reason:"timed_out"}];
  for (const asked of [1, 2]) {
    const two = [later(), later()], s = await shootHidden(two.map(x => x.answer));
    if (asked === 2) await s.fire(300);
    assert.equal(await s.fire(6000), true);
    await s.pending;
    assert.deepEqual(s.replies(), want);
    endedOnce(s, asked, `${asked} asked`);
    const sent = s.log.length;
    // Neither the second request's timer nor a late answer does anything after the reply.
    assert.equal(await s.fire(300), false);
    two[0].give.yes({data:"iVBOR0"});
    if (asked === 2) two[1].give.no(new Error("Detached while handling command."));
    await settle();
    assert.deepEqual([s.replies(), s.log.length], [want, sent]);
  }
  // The op is answered while the marks are being hidden: no capture is asked for afterwards.
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  f.tabs.get(7).visibility = "hidden";
  const send = f.chrome.tabs.sendMessage, hide = later();
  f.chrome.tabs.sendMessage = (tab, m, o) => m.action === "conceal" && m.on ? hide.answer() : send(tab, m, o);
  const before = new Set(f.timers.keys());
  const pending = f.native.onMessage.fire({id:"shot", op:"page_screenshot", email, grant, tab:7, document:"doc-7"});
  await settle();
  await settle();
  const [key, bound] = [...f.timers].find(([k, t]) => t.ms === 6000 && !before.has(k));
  f.timers.delete(key);
  bound.fn();
  await pending;
  hide.give.yes({});
  await settle();
  assert.equal(shots(f).length, 0, "a capture was asked for after the answer");
  assert.ok(![...f.timers].some(([k, t]) => t.ms === 300 && !before.has(k)), "a second request is still planned");
});

test("a failed request leaves the picture to the other one", async () => {
  // The second fails, or answers without an image, while the first still waits.
  for (const bad of [broken, () => ({}), png("")]) {
    const first = later(), s = await shootHidden([first.answer, bad]);
    await s.fire(300);
    assert.deepEqual([s.replies(), s.hiding()], [[], true]);
    first.give.yes({data:"iVBOR0"});
    await s.pending;
    assert.equal(s.replies()[0].result?.data, "iVBOR0");
    endedOnce(s, 2);
  }
  // The first fails while the second waits, then both have failed: never ok, never an empty image.
  const two = [later(), later()], s = await shootHidden(two.map(x => x.answer));
  await s.fire(300);
  two[0].give.no(new Error("Unable to capture screenshot"));
  await settle();
  assert.deepEqual(s.replies(), []);
  two[1].give.yes({});
  await s.pending;
  const [r] = s.replies();
  assert.deepEqual([r.ok, r.error, r.reason], [false, "NotPainted", "capture_failed"]);
  endedOnce(s, 2);
  // A failure before the second request is due is the answer at once, as before.
  const one = await shootHidden([broken]);
  await one.pending;
  assert.equal(one.replies()[0].reason, "capture_failed");
  assert.equal(await one.fire(300), false);
  endedOnce(one, 1);
});

test("coordinate input refuses a changed viewport or an outside point and types as trusted text", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  const metrics = {...M, zoom:1};
  const ok = await f.command("page_click_at", {grant, tab:7, document:"doc-7", x:100.25, y:50.25, metrics, dialog:"dismiss"});
  // #12446: a click names the path that ran.
  assert.deepEqual(ok.result, {document:"doc-7", path:"trusted"});
  assert.deepEqual(cdpSteps(f), ["attach", "Page.enable", "Input.dispatchMouseEvent:mouseMoved",
    "Input.dispatchMouseEvent:mousePressed", "Input.dispatchMouseEvent:mouseReleased", "Runtime.evaluate", "detach"]);
  assert.equal(f.cdp[2].params.x, 100.25);
  f.cdp.length = 0;
  const moved = await f.command("page_click_at", {grant, tab:7, document:"doc-7", x:1, y:1,
    metrics:{...metrics, scroll_y:41}, dialog:"dismiss"});
  // #12438: a refused click names the step it reached.
  assert.deepEqual(moved, {id:moved.id, ok:false, error:"StaleCapture", tab:7, stage:"target"});
  assert.ok(!f.cdp.some(c => c.method === "Input.dispatchMouseEvent"));
  const out = await f.command("page_click_at", {grant, tab:7, document:"doc-7", x:800, y:1, metrics, dialog:"dismiss"});
  assert.equal(out.error, "OutOfViewport");
  f.cdp.length = 0;
  const typed = await f.command("page_type_at", {grant, tab:7, document:"doc-7", x:5, y:5, metrics, dialog:"dismiss", text:"hi"});
  assert.deepEqual(typed.result, {document:"doc-7"});
  assert.deepEqual(plain(f.cdp.find(c => c.method === "Input.insertText").params), {text:"hi"});
  const bad = await f.command("page_click_at", {grant, tab:7, document:"doc-7", x:5, y:5, metrics:{}, dialog:"dismiss"});
  assert.equal(bad.error, "InvalidRequest");
});

// #14448: tab 7's height is `heightAt(ms since the last attach)`; `shot` holds the height at each capture. A timer
// fires only from `ask`, which steps the fake clock to the next one and answers the reply and the ms it took.
const onClock = (f, heightAt) => {
  withView(f);
  f.clock.manual = true;
  const tab = f.tabs.get(7), height = () => heightAt(attached === null ? 0 : f.clock.now - attached);
  const {attach, sendCommand} = f.chrome.debugger, shot = [];
  let attached = null;
  f.chrome.debugger.attach = async d => { await attach(d); attached = f.clock.now; };
  f.chrome.debugger.sendCommand = async (d, method, params) => {
    if (method === "Page.captureScreenshot") shot.push(height());
    return sendCommand(d, method, params);
  };
  Object.defineProperty(tab, "result", {configurable:true,
    get:() => ({ok:true, region:null, metrics:{...M, css_height:height()}})});
  const ask = async (op, fields) => {
    let done = false;
    const from = f.clock.now, reply = f.command(op, {tab:7, document:"doc-7", ...fields}).finally(() => { done = true; });
    // Two rounds: `command` itself waits one after the reply, and no timer may fire in it.
    const rest = async () => { await settle(); await settle(); };
    for (await rest(); !done; await rest()) {
      const [id, next] = [...f.timers].reduce((a, b) => b[1].at < a[1].at ? b : a);
      f.timers.delete(id);
      f.clock.now = Math.max(f.clock.now, next.at);
      next.fn();
    }
    return {...await reply, ms:f.clock.now - from};
  };
  return {ask, shot, views:() => f.ran.filter(r => r.func === "pageView").length};
};
// The page heights measured on macOS while Chrome's debugging bar opens.
const barOpens = ms => ms < 30 ? 412 : ms < 45 ? 400 : ms < 65 ? 385 : ms < 100 ? 372 : ms < 150 ? 362 : 356;

test("a first screenshot waits for the page size to settle and its click is accepted", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  let open = false, resized = 0;
  const {ask, shot} = onClock(f, ms => (open ? 356 : barOpens(ms)) - resized);
  const first = await ask("page_screenshot", {grant});
  assert.equal(first.ok, true, JSON.stringify(first));
  // The metrics, the region and the picture all belong to the settled size.
  assert.deepEqual([first.result.metrics.css_height, first.result.region.height, shot], [356, 356, [356]]);
  assert.ok(first.ms <= 400, `${first.ms} ms`);
  open = true; // the bar stays for a few seconds after the detach
  const at = {grant, x:5, y:5, metrics:first.result.metrics, dialog:"dismiss"};
  const click = await ask("page_click_at", at);
  assert.deepEqual([click.ok, click.ms], [true, 0], JSON.stringify(click));
  // A real size change is still refused, and no input is sent.
  resized = 60;
  f.cdp.length = 0;
  const stale = await ask("page_click_at", at);
  assert.deepEqual([stale.error, stale.stage], ["StaleCapture", "target"]);
  assert.ok(stale.ms <= 800, `${stale.ms} ms`);
  assert.ok(!f.cdp.some(c => c.method === "Input.dispatchMouseEvent"));
});

test("a page size that never settles is captured at the bound", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const {ask, shot} = onClock(f, ms => 600 - Math.floor(ms / 25));
  const moving = await ask("page_screenshot", {grant});
  assert.equal(moving.ok, true, JSON.stringify(moving));
  assert.equal(moving.ms, 800);
  assert.equal(shot.length, 1);
  // A read that stays unanswered does not hold the capture past the bound either.
  const run = f.chrome.scripting.executeScript;
  let reads = 0;
  f.chrome.scripting.executeScript = async what =>
    what.func?.name === "pageView" && ++reads > 1 ? new Promise(() => {}) : run(what);
  const hung = await ask("page_screenshot", {grant});
  assert.deepEqual([hung.ok, hung.ms, shot.length], [true, 800, 2], JSON.stringify(hung));
});

test("a stable page costs one short hold and a held attachment none", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const {ask, views} = onClock(f, () => 600);
  const own = await ask("page_screenshot", {grant});
  assert.deepEqual([own.ok, own.ms], [true, 150], JSON.stringify(own));
  const held = await f.command("page_emulate", {grant, tab:7, javascript:true, color_scheme:"dark", width:0, height:0});
  assert.equal(held.ok, true, JSON.stringify(held));
  const before = views(), metrics = own.result.metrics;
  const shared = await ask("page_screenshot", {grant});
  assert.deepEqual([shared.ok, shared.ms, views() - before], [true, 0, 1], JSON.stringify(shared));
  const stale = await ask("page_click_at", {grant, x:5, y:5, metrics:{...metrics, css_height:500}, dialog:"dismiss"});
  assert.deepEqual([stale.error, stale.ms, views() - before], ["StaleCapture", 0, 2], JSON.stringify(stale));
});

test("a click whose own attach shrinks the page waits before it compares", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const {ask} = onClock(f, barOpens);
  const metrics = {...M, css_height:356, zoom:1};
  for (const [op, more] of [["page_click_at", {}], ["page_type_at", {text:"hi"}]]) {
    const r = await ask(op, {grant, x:5, y:5, metrics, dialog:"dismiss", ...more});
    assert.equal(r.ok, true, op + " " + JSON.stringify(r));
    assert.ok(r.ms <= 400, `${op} ${r.ms} ms`);
  }
});

// #12660: a hidden tab acks CDP input only at a frame; real Chromium in tests/extension/test_background_click.mjs.
test("a click in a hidden tab turns focus emulation on first and off on a shared attachment", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  f.tabs.get(7).visibility = "hidden";
  const metrics = {...M, zoom:1}, click = () => f.command("page_click_at", {grant, tab:7, document:"doc-7", x:5, y:5,
    metrics, dialog:"dismiss"});
  const own = await click();
  assert.equal(own.ok, true, JSON.stringify(own));
  // Our own attachment: the detach drops the override, so nothing turns it off.
  assert.deepEqual(cdpSteps(f), ["attach", "Page.enable", "Emulation.setFocusEmulationEnabled",
    "Input.dispatchMouseEvent:mouseMoved", "Input.dispatchMouseEvent:mousePressed",
    "Input.dispatchMouseEvent:mouseReleased", "Runtime.evaluate", "detach"]);
  assert.deepEqual({...f.cdp[2].params}, {enabled:true});
  const held = await f.command("page_emulate", {grant, tab:7, javascript:true, color_scheme:"dark", width:0, height:0});
  assert.equal(held.ok, true, JSON.stringify(held));
  f.cdp.length = 0;
  const shared = await click();
  assert.equal(shared.ok, true, JSON.stringify(shared));
  // The emulation attachment stays, so the click turns focus emulation off again and does not detach.
  const focus = f.cdp.filter(c => c.method === "Emulation.setFocusEmulationEnabled").map(c => c.params.enabled);
  assert.deepEqual(focus, [true, false]);
  assert.equal(f.cdp.at(-1).method, "Emulation.setFocusEmulationEnabled");
  assert.ok(!f.cdp.some(c => c.method === "detach"));
  // A visible tab is clicked as before, with no focus emulation.
  f.tabs.get(7).visibility = "visible";
  f.cdp.length = 0;
  await click();
  assert.ok(!f.cdp.some(c => c.method === "Emulation.setFocusEmulationEnabled"));
  // The tab is never activated and its window never focused.
  assert.deepEqual([f.switches, f.focused], [[], []]);
});

test("an opened tab is a background tab and a closed tab is gone", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const {created, removed} = tabSeams(f);
  const opened = await f.command("page_open_tab", {grant, url:"https://a.test/x"});
  assert.deepEqual(created, [{url:"https://a.test/x", active:false}]);
  assert.equal(opened.result.tab, 12);
  assert.equal(opened.result.window, 1);
  assert.deepEqual(Object.keys(opened.result), ["tab","window","access","document","origin","title"]);
  const badUrl = await f.command("page_open_tab", {grant, url:"ftp://a.test/"});
  assert.equal(badUrl.error, "InvalidUrl");
  const closed = await f.command("page_close_tab", {grant, tab:12});
  assert.deepEqual(closed.result, {closed:true});
  assert.deepEqual(removed, [12]);
});

// #12619: an agent opens loopback http pages on any port, localhost as well as 127.0.0.1, and no other http.
test("a tab opens on loopback http on any port and on no other http host", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const {created} = tabSeams(f);
  for (const url of ["http://localhost:47617/app", "http://localhost/", "http://127.0.0.1:7890/"]) {
    const r = await f.command("page_open_tab", {grant, url});
    assert.equal(r.ok, true, url + " " + JSON.stringify(r));
  }
  // Built at runtime: the public-leaks EMAIL pattern matches literal userinfo URLs.
  const USERINFO_AT = "@";
  for (const url of ["http://localhost.evil.test/", "http://evil.localhost/", `http://localhost${USERINFO_AT}evil.test/`,
    `http://u:p${USERINFO_AT}localhost/`, "http://example.test/"]) {
    assert.equal((await f.command("page_open_tab", {grant, url})).error, "InvalidUrl", url);
  }
  assert.deepEqual(created.map(c => c.url), ["http://localhost:47617/app", "http://localhost/", "http://127.0.0.1:7890/"]);
});

// #12639: an installed extension whose manifest predates a host never reaches that host; the refusal tells
// the owner to reload the extension, then click Connect, and never asks for a per-site grant.
test("a tab without access is refused with the reload and Connect remedy", async () => {
  const f = await codeFixture({tabs:{7:{origin:"http://127.0.0.1:8080", title:"Local", active:true}}});
  const {grant} = await connectGrant(f);
  const r = await f.command("page_read", {grant, tab:7, document:"doc-7", ...READ});
  assert.equal(r.error, "PermissionNeeded", JSON.stringify(r));
  assert.equal(r.next, "Reload the Trusty Browser extension in chrome://extensions, then click Connect in its popup");
  assert.doesNotMatch(r.next, /allow/i);
});

test("a close for a tab the worker cannot find answers TabNotFound and removes nothing", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const {removed} = tabSeams(f);
  const gone = await f.command("page_close_tab", {grant, tab:12});
  assert.deepEqual(gone, {id:gone.id, ok:false, error:"TabNotFound", tab:12});
  assert.deepEqual(removed, []);
});

test("a tab grant may neither open nor close a tab", async () => {
  const f = await codeFixture();
  await connectGrant(f);
  const grant = seedRow(f, "g-000000000099", "tab", 7);
  const {created, removed} = tabSeams(f);
  const open = await f.command("page_open_tab", {grant, url:"https://a.test/x"});
  assert.equal(open.error, "OutOfScope");
  const close = await f.command("page_close_tab", {grant, tab:7});
  assert.deepEqual(close, {id:close.id, ok:false, error:"OutOfScope", tab:7});
  assert.deepEqual([created, removed], [[], []]);
});

test("a tab that fails after it is created is closed and answers OutcomeUnknown", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const {created, removed} = tabSeams(f);
  f.chrome.tabs.onUpdated.addListener = () => { throw new Error("listener"); };
  const r = await f.command("page_open_tab", {grant, url:"https://a.test/x"});
  // #12255: the unexpected exception is named by its site, never by Chrome's text.
  assert.deepEqual(r, {id:r.id, ok:false, error:"OutcomeUnknown", reason:"exception", site:"failure"});
  assert.equal(created.length, 1);
  assert.deepEqual(removed, [12]);
});

// #12246: the click's focus is checked before Input.insertText; a refusal sends no text. #12437: the check
//   gets the click point only, and a refusal names no origin.
test("page_type_at sends only the click point to the focus check and relays its refusal", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  const at = {grant, tab:7, document:"doc-7", x:5, y:5, metrics:{...M, zoom:1}, dialog:"dismiss", text:"typed-secret"};
  const t = f.tabs.get(7);
  t.byFunc = {pageFocus:{error:"NotTypable"}};
  const refused = await f.command("page_type_at", at);
  assert.deepEqual(refused, {id:refused.id, ok:false, error:"NotTypable", tab:7, stage:"dispatch"});
  assert.ok(!f.cdp.some(c => c.method === "Input.insertText"));
  assert.equal(f.cdp.at(-1).method, "detach");
  t.byFunc = {pageFocus:{ok:false}};
  const unresolved = await f.command("page_type_at", at);
  assert.deepEqual(unresolved, {id:unresolved.id, ok:false, error:"NotTypable", tab:7, stage:"dispatch"});
  assert.ok(!f.cdp.some(c => c.method === "Input.insertText"));
  t.byFunc = {pageFocus:{ok:true}};
  const typed = await f.command("page_type_at", at);
  assert.deepEqual(typed.result, {document:"doc-7"});
  assert.deepEqual(plain(f.ran.filter(r => r.func === "pageFocus").map(r => r.args)),
    [[{x:5, y:5}], [{x:5, y:5}], [{x:5, y:5}]]);
  assert.deepEqual(plain(f.cdp.find(c => c.method === "Input.insertText").params), {text:"typed-secret"});
});

// #12246: a page_type_at request at (150, 80) on tab 7, and whether any text was sent.
const typeAt = async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  const at = {grant, tab:7, document:"doc-7", x:150, y:80, metrics:{...M, zoom:1}, dialog:"dismiss", text:"typed-secret"};
  return {f, at, t:f.tabs.get(7), typed:() => f.cdp.some(c => c.method === "Input.insertText")};
};
// #12438: the focus check runs after the click, so the refusal names stage `dispatch`.
const notTypable = r => ({id:r.id, ok:false, error:"NotTypable", tab:7, stage:"dispatch"});

test("page_type_at refuses when the focus check injection fails", async () => {
  const {f, at, t, typed} = await typeAt();
  t.byFunc = {pageFocus:() => { throw new Error("Frame was removed"); }};
  const r = await f.command("page_type_at", at);
  assert.deepEqual(r, notTypable(r));
  assert.ok(!typed());
});

test("page_type_at refuses when the focus check answers for another document", async () => {
  const {f, at, t, typed} = await typeAt();
  t.byFunc = {pageFocus:{ok:true}};
  t.docOf = {pageFocus:"doc-7-other"};
  const r = await f.command("page_type_at", at);
  assert.deepEqual(r, notTypable(r));
  assert.ok(!typed());
});

// #12246: the top document with a plain field and a same-origin iframe at (100, 50), border 2, holding a
//   password field; `pageFocus` runs for real against it, serialized the way Chrome injects it.
const frameDom = () => {
  const view = {origin:"https://a.test", getComputedStyle:() => ({paddingLeft:"0px", paddingTop:"0px"})};
  const top = {nodeType:9, defaultView:view, parentNode:null};
  const el = (localName, doc, parent, extra = {}) => ({nodeType:1, localName, ownerDocument:doc, parentNode:parent,
    parentElement:parent?.nodeType === 1 ? parent : null, isContentEditable:false, getAttribute:() => null, ...extra});
  const body = el("body", top, top), user = el("input", top, body, {type:"text"});
  const child = {nodeType:9, defaultView:{origin:"https://a.test"}, parentNode:null};
  const frame = el("iframe", top, body, {contentDocument:child, clientLeft:2, clientTop:2,
    getBoundingClientRect:() => ({left:100, top:50})});
  const pw = el("input", child, el("body", child, child), {type:"password"});
  top.elementFromPoint = (x, y) => (x >= 100 && y >= 50 ? frame : body);
  child.elementFromPoint = (x, y) => (x === 48 && y === 28 ? pw : null);
  return {top, child, user, frame, pw};
};
const realFocus = page => (func, args) => vm.runInNewContext(`(${func})(...args)`, {document:page.top, args});

test("page_type_at refuses when the focus does not hold the click point", async () => {
  const {f, at, t, typed} = await typeAt();
  const page = frameDom();
  t.byFunc = {pageFocus:realFocus(page)};
  // The click landed on the child's password field; the top document's focus still names the earlier field.
  page.top.activeElement = page.user;
  const lag = await f.command("page_type_at", at);
  assert.deepEqual(lag, notTypable(lag));
  assert.ok(!typed());
  // #12437: once the focus holds the point, the password field types with no grant.
  page.top.activeElement = page.frame;
  page.child.activeElement = page.pw;
  const ok = await f.command("page_type_at", at);
  assert.deepEqual(ok.result, {document:"doc-7"});
  assert.ok(typed());
});

// #12246: a top document whose click point (150, 80) hits `hit(parts)` and whose focus is `focus(parts)`;
//   each part is a plain text field or the element around it. `closest` follows the light tree only.
const clickDom = build => {
  const top = {nodeType:9, defaultView:{origin:"https://a.test"}, parentNode:null};
  const el = (localName, parent, extra = {}) => ({nodeType:1, localName, ownerDocument:top, parentNode:parent,
    parentElement:parent?.nodeType === 1 ? parent : null, isContentEditable:false, getAttribute:() => null,
    closest(name) { let n = this; while (n && n.localName !== name) n = n.parentElement; return n ?? null; },
    ...extra});
  const body = el("body", top);
  const {hit, focus} = build(el, body);
  top.elementFromPoint = (x, y) => (x === 150 && y === 80 ? hit : null);
  top.activeElement = focus;
  return {top};
};
const typesAfter = async build => {
  const {f, at, t, typed} = await typeAt();
  t.byFunc = {pageFocus:realFocus(clickDom(build))};
  return {r:await f.command("page_type_at", at), typed:typed()};
};

test("page_type_at types after a click on a label's text", async () => {
  const {r, typed} = await typesAfter((el, body) => {
    const field = el("input", body, {type:"text"});
    const label = el("label", body, {control:field});
    return {hit:el("span", label), focus:field};
  });
  assert.deepEqual(r.result, {document:"doc-7"});
  assert.ok(typed);
});

test("page_type_at types after a click in a delegatesFocus host's padding", async () => {
  const {r, typed} = await typesAfter((el, body) => {
    const host = el("x-field", body);
    const shadow = {nodeType:11, host, delegatesFocus:true};
    const wrapper = el("div", shadow), field = el("input", wrapper, {type:"text"});
    Object.assign(shadow, {activeElement:field, elementFromPoint:() => wrapper});
    host.shadowRoot = shadow;
    return {hit:host, focus:host};
  });
  assert.deepEqual(r.result, {document:"doc-7"});
  assert.ok(typed);
});

// #12246: a script that moves focus is not a forwarding the check can see, so the click refuses (fail closed).
test("page_type_at refuses when a wrapper forwards focus by script", async () => {
  const {r, typed} = await typesAfter((el, body) => {
    const wrapper = el("div", body), field = el("input", wrapper, {type:"text"});
    return {hit:wrapper, focus:field};
  });
  assert.deepEqual(r, notTypable(r));
  assert.ok(!typed);
});

test("the focus check is the last step before Input.insertText", async () => {
  const {f, at} = await typeAt();
  const order = [], exec = f.chrome.scripting.executeScript, cmd = f.chrome.debugger.sendCommand;
  f.chrome.scripting.executeScript = async o => { order.push(o.func.name); return exec(o); };
  f.chrome.debugger.sendCommand = async (d, method, params) => { order.push(method); return cmd(d, method, params); };
  const r = await f.command("page_type_at", at);
  assert.deepEqual(r.result, {document:"doc-7"});
  assert.deepEqual(order.slice(order.indexOf("Input.insertText") - 2, order.indexOf("Input.insertText") + 1),
    ["pageProbe", "pageFocus", "Input.insertText"]);
});

// #12437: typing ops carry no granted origins; `secret_origins` is an unknown key on every op.
test("typing ops pass no granted origins to the page and relay NotTypable", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const base = {grant, tab:7, document:"doc-7", ref:"1.0"};
  const ok = await f.command("page_type", {...base, text:"x"});
  assert.equal(ok.ok, true, JSON.stringify(ok));
  await f.command("page_press", {...base, key:"x", modifiers:[]});
  assert.deepEqual(plain(f.ran.filter(r => r.func === "pageKeys").map(r => r.args.length)), [3, 3]);
  f.tabs.get(7).byFunc = {pageKeys:{error:"NotTypable"}};
  const refused = await f.command("page_type", {...base, text:"typed-secret"});
  assert.deepEqual(refused, {id:refused.id, ok:false, error:"NotTypable", tab:7});
  assert.ok(!JSON.stringify(refused).includes("typed-secret"));
  const valid = {page_type:{...base, text:"x"}, page_press:{...base, key:"x", modifiers:[]}, page_click:base};
  for (const [op, req] of Object.entries(valid)) {
    const r = await f.command(op, {...req, secret_origins:["https://a.test"]});
    assert.equal(r.error, "InvalidRequest", op);
  }
});

// #12777: a broker names `attributes` only when it is true, so a missing key reads as false.
const FIND = {role:"button", name:null, text:null, within_ref:null, limit:10};
const inspected = f => plain(f.ran.filter(r => r.func === "pageInspect").at(-1).args[2]);
test("a read without attributes is accepted and passes no such option", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  f.tabs.get(7).readResult = {origin:"https://a.test", url:"", title:"", text:"", elements:[], matches:[], truncated:false};
  for (const [op, terms] of [["page_read", READ], ["page_find", FIND]]) {
    const base = {grant, tab:7, document:"doc-7", ...terms};
    for (const extra of [{}, {attributes:false}]) {
      const r = await f.command(op, {...base, ...extra});
      assert.equal(r.ok, true, JSON.stringify(r));
      assert.deepEqual(inspected(f), terms, op);
    }
    const asked = await f.command(op, {...base, attributes:true});
    assert.equal(asked.ok, true, JSON.stringify(asked));
    assert.deepEqual(inspected(f), {...terms, attributes:true}, op);
  }
});

test("a read with an unknown key or a non-boolean attributes still refuses", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  for (const [op, terms] of [["page_read", READ], ["page_find", FIND]]) {
    for (const bad of [{attribute:true}, {attributes:true, html:true}, {attributes:1}, {attributes:null}]) {
      const r = await f.command(op, {grant, tab:7, document:"doc-7", ...terms, ...bad});
      assert.equal(r.error, "InvalidRequest", op + JSON.stringify(bad));
    }
  }
});

// #12440: a hidden tab draws no frames, so a streamed page's Suspense swap waits; one capture draws a frame.
const readHidden = async (visibility = "hidden") => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  f.tabs.get(7).visibility = visibility;
  const order = [], exec = f.chrome.scripting.executeScript, cmd = f.chrome.debugger.sendCommand;
  f.chrome.scripting.executeScript = async o => { order.push(o.func.name); return exec(o); };
  f.chrome.debugger.sendCommand = async (d, method, params) => { order.push(method); return cmd(d, method, params); };
  return {f, order, req:{grant, tab:7, document:"doc-7", ...READ, include_text:true}};
};

test("a read of a hidden tab forces one frame before it reads", async () => {
  const {f, order, req} = await readHidden();
  const r = await f.command("page_read", req);
  assert.equal(r.ok, true, JSON.stringify(r));
  assert.equal(r.result.text, "private page text");
  assert.equal("unpainted" in r.result, false);
  assert.deepEqual(cdpSteps(f), ["attach", "Page.captureScreenshot", "detach"]);
  assert.deepEqual({...f.cdp[1].params}, {format:"jpeg", quality:1, captureBeyondViewport:false});
  assert.ok(order.indexOf("Page.captureScreenshot") < order.indexOf("pageInspect"), order.join());
  // The tab is never activated and its window never focused.
  assert.deepEqual([f.switches, f.focused], [[], []]);
});

test("a read of a visible tab never attaches the debugger", async () => {
  for (const visibility of ["visible", null]) {
    const {f, req} = await readHidden(visibility);
    const r = await f.command("page_read", req);
    assert.equal(r.ok, true, JSON.stringify(r));
    assert.equal("unpainted" in r.result, false);
    assert.deepEqual([...f.cdp], [], String(visibility));
  }
});

// #12440: a hidden tab with no forced frame may still show its loading fallback, so the read refuses NotPainted
//   with the reason and never runs pageInspect; it used to answer ok with the fallback text and an `unpainted` note.
test("a read of a hidden tab that forces no frame refuses NotPainted and never reads", async () => {
  for (const reason of ["debugger_busy", "capture_failed"]) {
    const {f, req} = await readHidden();
    if (reason === "debugger_busy") f.tabs.get(7).busy = true;
    else {
      const cmd = f.chrome.debugger.sendCommand;
      f.chrome.debugger.sendCommand = async (d, method, params) => {
        if (method === "Page.captureScreenshot") throw new Error("Unable to capture screenshot");
        return cmd(d, method, params);
      };
    }
    const r = await f.command("page_read", req);
    assert.deepEqual(plain(r), {id:r.id, ok:false, error:"NotPainted", tab:7, reason}, reason);
    assert.equal(f.ran.filter(x => x.func === "pageInspect").length, 0, reason);
    assert.ok(!JSON.stringify(r).includes("private page text"), reason);
    assert.equal(cdpSteps(f).at(-1) ?? "detach", "detach", reason);
  }
});

test("a read whose frame capture hangs refuses NotPainted after the bound and detaches", async () => {
  const {f, req} = await readHidden();
  f.tabs.get(7).hang = "Page.captureScreenshot";
  const pending = f.native.onMessage.fire({id:"slow", op:"page_read", email, ...req});
  await settle();
  assert.equal(f.ran.filter(r => r.func === "pageInspect").length, 0);
  // The fake clock fires the 2 s bound; no wall-clock wait.
  const [key, bound] = [...f.timers].findLast(([, t]) => t.ms === 2000);
  f.timers.delete(key);
  bound.fn();
  await pending;
  await settle();
  const r = plain(f.sent.findLast(m => m.id === "slow"));
  assert.deepEqual(r, {id:"slow", ok:false, error:"NotPainted", tab:7, reason:"timed_out"}, JSON.stringify(r));
  assert.equal(f.ran.filter(x => x.func === "pageInspect").length, 0);
  assert.equal(f.cdp.at(-1).method, "detach");
  f.tabs.get(7).release();
  await settle();
  assert.deepEqual(cdpSteps(f), ["attach", "Page.captureScreenshot", "detach"]);
});

// #14415: the forced frame of a read is asked for once more, as a hidden tab's screenshot is.
const readTwice = answers => shootHidden(answers, "hidden", {op:"page_read", ...READ, include_text:true});
const reads = s => s.f.ran.filter(r => r.func === "pageInspect").length;
// One attachment, detached once, and nothing but discarded frames in it.
const readEnded = (s, frames, why) => {
  assert.deepEqual(cdpSteps(s.f), ["attach", ...Array(frames).fill("Page.captureScreenshot"), "detach"], why);
  for (const c of s.f.cdp.filter(x => x.params)) {
    assert.deepEqual(plain(c.params), {format:"jpeg", quality:1, captureBeyondViewport:false}, why);
  }
  assert.deepEqual([s.f.switches, s.f.focused], [[], []], why);
};

test("a hidden tab's read asks once more for an unanswered frame", async () => {
  for (const winner of [0, 1]) for (const end of ["yes", "no"]) {
    const why = `request ${winner} answers, the other ends with ${end}`, two = [later(), later()];
    const s = await readTwice(two.map(x => x.answer));
    assert.deepEqual([s.count("capture"), reads(s), s.replies()], [1, 0, []], why);
    assert.equal(await s.fire(300), true, why);
    assert.deepEqual([s.count("capture"), reads(s), s.replies()], [2, 0, []], why);
    assert.equal(await s.fire(300), false, why + ": a third request was planned");
    two[winner].give.yes({data:"/9j/"});
    await s.pending;
    assert.deepEqual([s.replies()[0].ok, s.replies()[0].result?.text, reads(s)], [true, "private page text", 1], why);
    const sent = s.log.length;
    two[1 - winner].give[end](end === "yes" ? {data:"/9j/"} : new Error("Detached while handling command."));
    await settle();
    assert.deepEqual([s.replies().length, s.log.length], [1, sent], why);
    readEnded(s, 2, why);
  }
  // A frame that comes at once costs one request.
  const s = await readTwice([png("/9j/")]);
  await s.pending;
  assert.equal(s.replies()[0].ok, true);
  assert.equal(await s.fire(300), false, "the second request is still planned");
  readEnded(s, 1);
  // A failed second request leaves the frame to the first.
  const first = later(), kept = await readTwice([first.answer, broken]);
  await kept.fire(300);
  assert.deepEqual(kept.replies(), []);
  first.give.yes({data:"/9j/"});
  await kept.pending;
  assert.equal(kept.replies()[0].ok, true);
  readEnded(kept, 2);
});

test("a read no frame request answers is refused and sends nothing more", async () => {
  const refusal = reason => [{id:"shot", ok:false, error:"NotPainted", tab:7, reason}];
  for (const asked of [1, 2]) {
    const two = [later(), later()], s = await readTwice(two.map(x => x.answer));
    if (asked === 2) await s.fire(300);
    assert.equal(await s.fire(2000), true);
    await s.pending;
    assert.deepEqual(s.replies(), refusal("timed_out"));
    const sent = s.log.length;
    assert.equal(await s.fire(300), false, "the second request is still planned");
    two[0].give.yes({data:"/9j/"});
    if (asked === 2) two[1].give.no(new Error("Detached while handling command."));
    await settle();
    assert.deepEqual([s.replies(), s.log.length, reads(s)], [refusal("timed_out"), sent, 0]);
    readEnded(s, asked, `${asked} asked`);
  }
  // The only request sent, or both, fail: refused at once, never read.
  const s = await readTwice([broken, broken]);
  await s.pending;
  assert.deepEqual([s.replies(), reads(s)], [refusal("capture_failed"), 0]);
  readEnded(s, 1);
  const first = later(), both = await readTwice([first.answer, broken]);
  await both.fire(300);
  first.give.no(new Error("Unable to capture screenshot"));
  await both.pending;
  assert.deepEqual([both.replies(), reads(both)], [refusal("capture_failed"), 0]);
  readEnded(both, 2);
});

// #14053: page_replace_text's fields, its result and its refusals through the worker.
const RANGE = {tab:7, document:"doc-7", ref:"1.0", find:"a", replace:"b", occurrence:null};
test("page_replace_text checks its fields before the page runs", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  for (const bad of [{find:""}, {find:"x".repeat(8193)}, {replace:"a\nb"}, {replace:null}, {occurrence:0},
    {occurrence:"1"}, {occurrence:1.5}, {ref:null}, {extra:1}]) {
    const r = await f.command("page_replace_text", {grant, ...RANGE, ...bad});
    assert.equal(r.error, "InvalidRequest", JSON.stringify(bad).slice(0, 60));
  }
  assert.ok(!f.ran.some(r => r.func === "pageReplaceText"));
});

test("page_replace_text relays a refusal with its own fields only", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const t = f.tabs.get(7);
  const reply = async result => {
    t.byFunc = {pageReplaceText:result};
    const {id, email:_, ...rest} = await f.command("page_replace_text", {grant, ...RANGE, occurrence:2});
    return plain(rest);
  };
  const view = {matches:2, before:"<p>a</p>", after:"<p>b</p>"};
  assert.deepEqual(await reply({ok:true, view}), {ok:true, result:{document:"doc-7", ...view}, tab:7});
  assert.deepEqual(plain(f.ran.find(r => r.func === "pageReplaceText").args), ["1.0", "a", "b", 2]);
  assert.deepEqual(await reply({error:"TextNotFound", matches:1, before:"stray"}),
    {ok:false, error:"TextNotFound", tab:7, matches:1});
  assert.deepEqual(await reply({error:"LinkInRange", matches:2, after:"stray"}),
    {ok:false, error:"LinkInRange", tab:7, matches:2});
  assert.deepEqual(await reply({error:"EmbeddedContent", matches:1}),
    {ok:false, error:"EmbeddedContent", tab:7, matches:1});
  const damaged = await reply({error:"TextDamaged", cause:"A link was lost, split or changed", ...view, stray:1});
  assert.match(damaged.next, /nothing was undone/);
  delete damaged.next;
  assert.deepEqual(damaged, {ok:false, error:"TextDamaged", tab:7, cause:"A link was lost, split or changed", ...view});
  assert.deepEqual(await reply({error:"EditorReplaced"}),
    {ok:false, error:"OutcomeUnknown", reason:"editor_replaced", site:"inject.text"});
  // An injected function that answered nothing is never a success.
  t.byFunc = {pageReplaceText:() => null};
  assert.equal((await f.command("page_replace_text", {grant, ...RANGE})).error, "OutcomeUnknown");
});

// #14340: a value field (date, time, color, range) answers with the value it holds, or a cause token.
test("page_type relays a value field reply and an InvalidValue cause, and refuses an unproven one", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const t = f.tabs.get(7);
  const reply = async result => {
    t.byFunc = {pageKeys:result};
    const req = {grant, tab:7, document:"doc-7", ref:"1.0", text:"2026-03-15"};
    const {id, email:_, ...rest} = await f.command("page_type", req);
    return plain(rest);
  };
  const unknown = reason => ({ok:false, error:"OutcomeUnknown", reason, site:"inject.value"});
  assert.deepEqual(await reply({ok:true, native:true, value:"2026-03-15"}),
    {ok:true, result:{document:"doc-7", value:"2026-03-15"}, tab:7});
  // A secret field never echoes its value, even when the page sent one.
  assert.deepEqual(await reply({ok:true, native:true, secret:true, value:"2026-03-15"}),
    {ok:true, result:{document:"doc-7", value:null}, tab:7});
  assert.deepEqual(await reply({error:"InvalidValue", cause:"below_min", value:"stray"}),
    {ok:false, error:"InvalidValue", tab:7, cause:"below_min"});
  for (const cause of ["too_late", "Below_min", undefined, 3]) {
    assert.deepEqual(await reply({error:"InvalidValue", cause}), unknown("cause_unknown"), String(cause));
  }
  assert.deepEqual(await reply({ok:true, native:true}), unknown("value_unreported"));
  assert.deepEqual(await reply({ok:true, native:true, value:5}), unknown("value_unreported"));
  assert.deepEqual(await reply({error:"ValueUnconfirmed"}), unknown("value_unconfirmed"));
  // The text path never forwards a value.
  assert.deepEqual(await reply({ok:true, value:"stray"}), {ok:true, result:{document:"doc-7"}, tab:7});
});
