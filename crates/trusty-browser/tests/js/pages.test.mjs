// Extension tests for the crate's own pages.js: tabs, screenshots and coordinate input (#11208, #11211).
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import test from "node:test";

import {cdpSteps, codeFixture, connectGrant, plain, seedRow, settle} from "./fixture.mjs";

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
  f.png = "A".repeat(700004);
  const big = await f.command("page_screenshot", {grant, tab:7, document:"doc-7"});
  assert.deepEqual(big, {id:big.id, ok:false, error:"CaptureTooLarge", tab:7});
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
  assert.equal(f.cdp.at(-1).method, "detach");
  f.tabs.get(7).release();
  await settle();
  assert.equal(shots(f).length, 1, "a retake ran after the capture returned");
});

test("coordinate input refuses a changed viewport or an outside point and types as trusted text", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  const metrics = {...M, zoom:1};
  const ok = await f.command("page_click_at", {grant, tab:7, document:"doc-7", x:100.25, y:50.25, metrics, dialog:"dismiss"});
  assert.deepEqual(ok.result, {document:"doc-7"});
  assert.deepEqual(cdpSteps(f), ["attach", "Page.enable", "Input.dispatchMouseEvent:mouseMoved",
    "Input.dispatchMouseEvent:mousePressed", "Input.dispatchMouseEvent:mouseReleased", "Runtime.evaluate", "detach"]);
  assert.equal(f.cdp[2].params.x, 100.25);
  f.cdp.length = 0;
  const moved = await f.command("page_click_at", {grant, tab:7, document:"doc-7", x:1, y:1,
    metrics:{...metrics, scroll_y:41}, dialog:"dismiss"});
  assert.deepEqual(moved, {id:moved.id, ok:false, error:"StaleCapture", tab:7});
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

// #12246: the click's focus is classified before Input.insertText; no grant, no text.
test("page_type_at into a secret field needs a typing grant", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  const at = {grant, tab:7, document:"doc-7", x:5, y:5, metrics:{...M, zoom:1}, dialog:"dismiss", text:"typed-secret"};
  const t = f.tabs.get(7);
  t.byFunc = {pageFocus:{error:"NotTypable", origin:"https://a.test"}};
  const refused = await f.command("page_type_at", at);
  assert.deepEqual(refused, {id:refused.id, ok:false, error:"NotTypable", tab:7, origin:"https://a.test"});
  assert.ok(!f.cdp.some(c => c.method === "Input.insertText"));
  assert.equal(f.cdp.at(-1).method, "detach");
  t.byFunc = {pageFocus:{ok:false}};
  const unresolved = await f.command("page_type_at", at);
  assert.deepEqual(unresolved, {id:unresolved.id, ok:false, error:"NotTypable", tab:7, origin:null});
  assert.ok(!f.cdp.some(c => c.method === "Input.insertText"));
  t.byFunc = {pageFocus:{ok:true}};
  const typed = await f.command("page_type_at", {...at, secret_origins:["https://a.test"]});
  assert.deepEqual(typed.result, {document:"doc-7"});
  assert.deepEqual(plain(f.ran.filter(r => r.func === "pageFocus").map(r => r.args)),
    [[[]], [[]], [["https://a.test"]]]);
  assert.deepEqual(plain(f.cdp.find(c => c.method === "Input.insertText").params), {text:"typed-secret"});
});

test("typing ops pass the granted origins to the page and relay NotTypable", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const base = {grant, tab:7, document:"doc-7", ref:"1.0"};
  const ok = await f.command("page_type", {...base, text:"x", secret_origins:["https://a.test"]});
  assert.equal(ok.ok, true, JSON.stringify(ok));
  await f.command("page_press", {...base, key:"x", modifiers:[]});
  assert.deepEqual(plain(f.ran.filter(r => r.func === "pageKeys").map(r => r.args[3])), [["https://a.test"], []]);
  f.tabs.get(7).byFunc = {pageKeys:{error:"NotTypable", origin:"https://a.test"}};
  const refused = await f.command("page_type", {...base, text:"typed-secret"});
  assert.deepEqual(refused, {id:refused.id, ok:false, error:"NotTypable", tab:7, origin:"https://a.test"});
  assert.ok(!JSON.stringify(refused).includes("typed-secret"));
  // Only the broker sends secret_origins, only on typing ops, and only well-formed.
  for (const bad of [[], ["ftp://a.test"], ["https://a.test/x"], "https://a.test"]) {
    const r = await f.command("page_type", {...base, text:"x", secret_origins:bad});
    assert.equal(r.error, "InvalidRequest", JSON.stringify(bad));
  }
  const click = await f.command("page_click", {...base, secret_origins:["https://a.test"]});
  assert.equal(click.error, "InvalidRequest");
});

// #12246 review: the typing frame is found by following frame ids from the top, never by focus state, so a
//   background tab (no frame has focus) types like a foreground one.
test("page_type_at follows the focus chain by frame id", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  withView(f);
  const at = {grant, tab:7, document:"doc-7", x:5, y:5, metrics:{...M, zoom:1}, dialog:"dismiss", text:"typed-secret"};
  const t = f.tabs.get(7);
  const hit = (frameId, result) => ({frameId, documentId:"c" + frameId, result});
  const inserts = () => f.cdp.filter(c => c.method === "Input.insertText").length;
  // A chain top -> 1 -> 2 -> ... -> n ending on a plain field.
  const chain = n => Array.from({length:n}, (_, i) => hit(i + 1, i + 1 < n ? {host:i + 2} : {ok:true}));
  const cases = [
    // Top -> cross-origin A (3) -> B (5): B's own answer decides, against B's origin.
    ["two-level secret", {host:3}, [hit(3, {host:5}), hit(5, {error:"NotTypable", origin:"https://c.test"})], {},
      "https://c.test"],
    ["two-level granted", {host:3}, [hit(3, {host:5}), hit(5, {ok:true})], {secret_origins:["https://c.test"]}, true],
    // A plain child field in a background tab: the answers carry no focus state at all.
    ["plain child", {host:3}, [hit(3, {ok:true})], {}, true],
    // Cross-origin A reads its same-origin child B itself; B's own answer is not on the chain (was two owners).
    ["nested same-origin", {host:3}, [hit(3, {ok:true}), hit(5, {ok:true})], {}, true],
    ["duplicate id", {host:3}, [hit(3, {ok:true}), hit(3, {ok:true})], {}, null],
    ["missing frame", {host:9}, [hit(3, {ok:true})], {}, null],
    ["cycle", {host:3}, [hit(3, {host:5}), hit(5, {host:3})], {}, null],
    ["back to the top", {host:0}, [], {}, null],
    ["undefined answer", {host:3}, [hit(3, undefined)], {}, null],
    ["malformed host", {host:"3"}, [hit(3, {ok:true})], {}, null],
    ["eight hops", {host:1}, chain(8), {}, true],
    ["nine hops", {host:1}, chain(9), {}, null],
  ];
  for (const [name, top, frames, extra, want] of cases) {
    t.byFunc = {pageFocus:top};
    t.frames = {pageFocus:frames};
    const before = inserts();
    const r = await f.command("page_type_at", {...at, ...extra});
    if (want === true) {
      assert.deepEqual(r.result, {document:"doc-7"}, name + " " + JSON.stringify(r));
      assert.equal(inserts(), before + 1, name);
    } else {
      assert.deepEqual(r, {id:r.id, ok:false, error:"NotTypable", tab:7, origin:want}, name);
      assert.equal(inserts(), before, name);
    }
  }
});
