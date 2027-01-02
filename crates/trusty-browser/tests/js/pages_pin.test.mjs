// #14813: commands fixed to the page the owner attached (extension/pages_pin.js), on the shipped worker over the
// fake Chrome. What the injected functions do in a page is tested in real Chromium: tests/extension/test_attached_page.mjs.
// Run: node --test crates/trusty-browser/tests/js/pages_pin.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import vm from "node:vm";

import {READ, cdpSteps, codeFixture, seedRow, settle} from "./fixture.mjs";

const URL_A = "https://a.test/list#/one", URL_B = "https://a.test/list#/two";
const PIN = {document:"doc-7", url:URL_A}, AT = {tab:7, document:"doc-7", pin:PIN};
const FIND = {role:"button", name:null, text:null, within_ref:null, limit:10, attributes:false};
const VIEW = {css_width:800, css_height:600, device_pixel_ratio:2, scroll_x:0, scroll_y:0};
const POINT = {x:10, y:20, metrics:{...VIEW, zoom:1}, dialog:"dismiss"};
const CAPTURE = {window_ms:60000, until:"window", include_bodies:false, url_filter:null, max_body_bytes:1000, reload:false};
const CONSOLE = {window_ms:1000, max_entries:100, reload:false};
// Every op a pinned command may be, with arguments that work on the fixture's page.
const ALLOWED = {
  page_tab:{}, page_read:READ, page_find:FIND, page_screenshot:{},
  page_timing:{kinds:["paint"], window_ms:0, max_entries:5, focus_emulation:false},
  page_capture_network:CAPTURE, page_capture_fetch:{capture:"0".repeat(32), from:0, offset:0}, page_console_read:CONSOLE,
  page_dom:{cursor:null, max_chars:50000},
  page_click:{ref:"1.0"}, page_hover:{ref:"1.0"}, page_type:{ref:"1.0", text:"hi"},
  page_replace_text:{ref:"1.0", find:"a", replace:"b", occurrence:null}, page_press:{ref:null, key:"Enter", modifiers:[]},
  page_scroll:{to:"down", ref:null, wait_ms:0}, page_select:{ref:"1.0", value:"x"},
  page_upload:{ref:"1.0", files:[{name:"a.txt", type:"text/plain", data:"aGk="}]}, page_drag:{ref:"1.0", target:"1.1"},
  page_click_at:POINT, page_type_at:{...POINT, text:"hi"},
};
// Ops with no document field.
const TAB_ONLY = ["page_tab", "page_capture_fetch"];
const fieldsOf = (op, extra) => {
  const {document, ...tab} = {...AT, ...extra};
  return TAB_ONLY.includes(op) ? {...tab, ...ALLOWED[op]} : {document, ...tab, ...ALLOWED[op]};
};
async function pinned(url = URL_A, options = {}) {
  const f = await codeFixture({held:true, ...options}), grant = seedRow(f, "g-1"), t = f.tabs.get(7);
  f.perms.held = true;
  t.url = url;
  f.chrome.debugger.onDetach = {addListener() {}, removeListener() {}};
  f.chrome.tabs.getZoom = async () => 1;
  // The fixture answers a read itself; `t.read` stands in for it.
  Object.defineProperty(t, "readResult", {get:() => t.read?.()});
  t.byFunc = {pageView:{ok:true, metrics:VIEW}, pageFocus:{ok:true}, pageSelect:{ok:true, changed:true, value:"x"},
    pageDom:{origin:"https://a.test", place:"", html:"<p></p>", seen:{}, frames:[]}};
  return {f, t, go:(op, extra = {}) => f.command(op, {grant, ...fieldsOf(op, extra)}),
    plain:(op, fields) => f.command(op, {grant, tab:7, ...fields})};
}
const refusal = ({ok, error, reason}) => ({ok, error, ...(reason ? {reason} : {})});
const CHANGED = {ok:false, error:"DocumentChanged"};
// The capture records.
const started = async f => {
  for (let i = 0; i < 4; i++) await settle();
  assert.ok(f.cdp.some(c => c.method === "Network.enable"));
};
const others = f => f.ran.filter(r => r.func !== "pagePin");

test("the ops a pinned command may be are exactly the listed ones", async () => {
  const {f} = await pinned();
  assert.deepEqual([...f.ctx.TrustyPin.OPS].sort(), Object.keys(ALLOWED).sort());
});

test("every op without a pin rule refuses a pin", async () => {
  const {f, plain} = await pinned();
  const cases = {page_navigate:{url:"https://a.test/x"}, page_back:{}, page_forward:{}, page_reload:{}, page_switch:{},
    page_downloads:{}, page_close_tab:{}, page_emulate:{javascript:true, color_scheme:null, width:0, height:0},
    page_headers:{origin:null, headers:[], ttl_s:60}, tab_mark:{client:null, project:null, on:true}, page_console_stop:{},
    page_dom_stop:{}};
  for (const [op, fields] of Object.entries(cases)) {
    const got = await plain(op, {...fields, pin:PIN});
    assert.equal(got.ok, false, op);
    assert.match(got.error, /^(NotAllowedOnAttachedPage|InvalidRequest)$/, op);
  }
  assert.deepEqual([f.ran, f.cdp, f.updates, f.switches], [[], [], [], []]);
});

test("arguments that leave the page are refused by name", async () => {
  const {f, go} = await pinned();
  for (const op of ["page_capture_network", "page_console_read"]) {
    ALLOWED[op] = {...ALLOWED[op], reload:true};
    const left = await go(op);
    ALLOWED[op] = {...ALLOWED[op], reload:false};
    assert.deepEqual([left.error, left.cause], ["NotAllowedOnAttachedPage", "reload"], op);
  }
  for (const [op, key] of [["page_click", "ref"], ["page_type", "ref"], ["page_read", "scope_ref"], ["page_find", "within_ref"]]) {
    const kept = ALLOWED[op];
    ALLOWED[op] = {...kept, [key]:"3:1.0"};
    const got = await go(op);
    ALLOWED[op] = kept;
    assert.deepEqual([got.error, got.cause], ["NotAllowedOnAttachedPage", "cross_origin_frame"], op);
  }
  assert.deepEqual([f.ran, f.cdp], [[], []]);
});

test("a malformed pin, or one of another document, is refused", async () => {
  const {f, go} = await pinned();
  for (const pin of [null, "x", {}, {document:"doc-7"}, {...PIN, tab:7}, {document:"", url:URL_A},
    {document:"doc-8", url:URL_A}, {document:"doc-7", url:"x".repeat(8193)}]) {
    assert.deepEqual(refusal(await go("page_read", {pin})), {ok:false, error:"InvalidRequest"}, JSON.stringify(pin));
  }
  assert.deepEqual(f.ran, []);
});

test("every allowed op runs on the attached page", async () => {
  const page = {origin:"https://a.test", url:URL_A, title:"t", text:"", elements:[], matches:[], truncated:false};
  for (const op of Object.keys(ALLOWED).filter(o => !["page_capture_network", "page_capture_fetch", "page_console_read"].includes(o))) {
    const {f, t, go} = await pinned();
    t.read = () => page;
    if (op === "page_screenshot") f.chrome.debugger.sendCommand = async () => ({data:"aGk="});
    const got = await go(op);
    if (got === undefined || !got.ok) assert.ok(["page_timing", "page_screenshot"].includes(op), op + JSON.stringify(got));
  }
});

test("after a route change every allowed op is refused and nothing runs or shows", async () => {
  for (const op of Object.keys(ALLOWED)) {
    const {f, go} = await pinned(URL_B), before = f.watchers();
    assert.deepEqual(await go(op), {id:"c1", ok:false, error:"DocumentChanged", tab:7}, op);
    assert.deepEqual([others(f), f.cdp, f.injected, f.marks], [[], [], [], []], op);
    assert.equal(f.watchers(), before, op);
  }
});

test("after a new document on the same address every allowed op is refused", async () => {
  for (const op of Object.keys(ALLOWED)) {
    const {f, t, go} = await pinned();
    t.doc = "doc-7-1";
    assert.deepEqual(refusal(await go(op)), CHANGED, op);
    assert.deepEqual([others(f), f.cdp, f.injected], [[], [], []], op);
  }
});

test("a closed tab, a page Chrome keeps us out of and withdrawn access have their own names", async () => {
  const gone = await pinned();
  gone.f.tabs.delete(7);
  assert.equal((await gone.go("page_read")).error, "TabNotFound");
  // The tab went to a page no extension may read: the site is still granted, so the page changed.
  const moved = await pinned();
  moved.t.origin = "chrome://settings";
  assert.equal((await moved.go("page_read")).error, "DocumentChanged");
  const shut = await pinned();
  shut.f.perms.held = false;
  const got = await shut.go("page_read");
  assert.equal(got.error, "PermissionNeeded");
  assert.equal("origin" in got, false, "the page there now is not named");
});

test("a result read while the page changed is thrown away", async () => {
  for (const op of ["page_read", "page_find"]) {
    const {t, go} = await pinned();
    t.read = () => {
      t.url = URL_B;
      return {origin:"https://a.test", url:URL_B, title:"zz-other", text:"zz-other", elements:[], matches:[], truncated:false};
    };
    const got = await go(op);
    assert.deepEqual(refusal(got), CHANGED, op);
    assert.equal(JSON.stringify(got).includes("zz-other"), false);
  }
});

test("a capture that saw another route is thrown away, also after the page came back", async () => {
  const {f, t, go} = await pinned();
  t.read = () => {
    // There and back: both checks see the attached address.
    f.updated(7, {url:URL_B});
    f.updated(7, {url:URL_A});
    return {origin:"https://a.test", url:URL_A, title:"t", text:"", elements:[], truncated:false};
  };
  assert.deepEqual(refusal(await go("page_read")), CHANGED);
  // Another tab's change, or a status alone, is no change of this page.
  t.read = () => {
    f.updated(8, {url:URL_B});
    f.updated(7, {status:"loading"});
    return {origin:"https://a.test", url:URL_A, title:"t", text:"", elements:[], truncated:false};
  };
  assert.equal((await go("page_read")).ok, true);
});

test("a running capture ends at the route change and leaves no buffer", async () => {
  const {f, go} = await pinned(), before = f.watchers();
  const running = go("page_capture_network");
  await started(f);
  f.updated(7, {url:URL_B});
  assert.deepEqual(refusal(await running), CHANGED);
  assert.equal(f.cdp.at(-1).method, "detach", "the debugger is released");
  assert.equal(f.watchers(), before);
});

test("a route change before the press sends no press", async () => {
  for (const op of ["page_click", "page_click_at", "page_type_at"]) {
    const {f, t, go} = await pinned();
    t.passed = 0;
    Object.assign(t, {moveAt:"mouseMoved", move:{url:URL_B}});
    assert.deepEqual(refusal(await go(op)), CHANGED, op);
    assert.equal(cdpSteps(f).includes("Input.dispatchMouseEvent:mousePressed"), false, op);
    assert.equal(cdpSteps(f).includes("Input.insertText"), false, op);
  }
});

test("a click the page stopped before its elements is DocumentChanged, a half-done one is unknown", async () => {
  for (const [passed, want] of [[0, CHANGED], [2, {ok:false, error:"OutcomeUnknown", reason:"page_moved"}]]) {
    const {t, go} = await pinned();
    t.guard = url => url === null ? {passed, stopped:1} : {};
    assert.deepEqual(refusal(await go("page_click")), want);
  }
  // The press itself moved the page: the release is not sent.
  const {f, t, go} = await pinned();
  Object.assign(t, {moveAt:"mousePressed", move:{url:URL_B}});
  assert.deepEqual(refusal(await go("page_click")), {ok:false, error:"OutcomeUnknown", reason:"page_moved"});
  assert.equal(cdpSteps(f).includes("Input.dispatchMouseEvent:mouseReleased"), false);
});

test("a press the guard did not see is an unknown outcome", async () => {
  const moved = {ok:false, error:"OutcomeUnknown", reason:"page_moved"};
  for (const op of ["page_click", "page_click_at", "page_type_at"]) {
    // A frame made after the guard took it: on this address or another, and also when a later step was refused.
    const {t, go} = await pinned();
    t.guard = url => url === null ? {passed:0, stopped:0} : {};
    assert.deepEqual(refusal(await go(op)), moved, op);
  }
  const {t, go} = await pinned();
  t.guard = url => url === null ? {passed:0, stopped:0} : {};
  t.byFunc.pageFocus = {error:"NotTypable"};
  assert.deepEqual(refusal(await go("page_type_at")), moved, "a refusal of the typing does not hide the press");
  // What the guard stopped was the end of a click whose press went elsewhere.
  t.guard = url => url === null ? {passed:0, stopped:1, late:true} : {};
  assert.deepEqual(refusal(await go("page_click")), moved);
  // The guard went with its document after the press: the press counts.
  const gone = await pinned();
  gone.t.guard = url => url === null ? {ok:false} : {};
  Object.assign(gone.t, {moveAt:"mousePressed", move:{doc:"doc-7-1"}});
  assert.deepEqual(refusal(await gone.go("page_click")), moved);
});

test("a click whose own release changes the page is a click", async () => {
  const {t, go} = await pinned();
  Object.assign(t, {moveAt:"mouseReleased", move:{url:URL_B}});
  assert.equal((await go("page_click")).ok, true);
  assert.deepEqual(refusal(await go("page_click")), CHANGED, "the next one is refused");
});

test("a coordinate click into a frame of another site is refused", async () => {
  const {f, t, go} = await pinned();
  t.guard = () => ({ok:undefined, error:"FrameUnreachable"});
  const got = await go("page_click_at");
  assert.deepEqual([got.error, got.cause], ["NotAllowedOnAttachedPage", "cross_origin_frame"]);
  assert.equal(cdpSteps(f).some(s => s.startsWith("Input.")), false);
});

test("page_type_at types in the page, where the address is checked", async () => {
  const {f, t, go} = await pinned();
  assert.equal((await go("page_type_at")).ok, true);
  const focus = f.ran.find(r => r.func === "pageFocus");
  assert.deepEqual(JSON.parse(JSON.stringify(focus.args)), [{x:10, y:20}, "hi", URL_A]);
  assert.equal(cdpSteps(f).includes("Input.insertText"), false);
  t.byFunc.pageFocus = {error:"DocumentChanged"};
  assert.deepEqual(refusal(await go("page_type_at")), {ok:false, error:"OutcomeUnknown", reason:"page_moved"},
    "the click was done");
});

test("what the page answers about a move reaches the caller by name", async () => {
  const funcs = {page_type:"pageKeys", page_press:"pageKeys", page_hover:"pageHover", page_scroll:"pageScroll",
    page_select:"pageSelect", page_upload:"pageSetFiles", page_drag:"pageDrag", page_replace_text:"pageReplaceText"};
  for (const [op, func] of Object.entries(funcs)) {
    const {f, t, go} = await pinned();
    t.byFunc[func] = {error:"DocumentChanged"};
    assert.deepEqual(refusal(await go(op)), CHANGED, op);
    assert.equal(f.ran.find(r => r.func === func).args.at(-1), URL_A, op + " carries the address");
    t.byFunc[func] = {error:"PageMoved"};
    assert.deepEqual(refusal(await go(op)), {ok:false, error:"OutcomeUnknown", reason:"page_moved"}, op);
  }
});

test("a stale ref on a changed page is named for the change", async () => {
  const {t, go} = await pinned();
  t.byFunc.pageKeys = () => { t.url = URL_B; return {error:"StaleElement"}; };
  assert.deepEqual(refusal(await go("page_type")), CHANGED);
  t.url = URL_A;
  t.byFunc.pageKeys = {error:"StaleElement"};
  assert.deepEqual(refusal(await go("page_type")), {ok:false, error:"StaleElement"});
});

test("a script click carries the address too", async () => {
  const {f, t, go} = await pinned();
  t.busy = true;
  f.chrome.debugger.attach = async () => { throw new Error("Cannot access a chrome-extension:// URL of different extension"); };
  t.byFunc.pageScriptClick = {error:"DocumentChanged"};
  assert.deepEqual(refusal(await go("page_click")), CHANGED);
  assert.equal(f.ran.find(r => r.func === "pageScriptClick").args.at(-1), URL_A);
});

test("the user's Cancel ends a pinned command and refuses the next", async () => {
  const {f, go} = await pinned();
  const running = go("page_capture_network");
  await started(f);
  f.chrome.runtime.onMessage.fire({type:"trusty-cancel", x:1, y:1},
    {id:"jabfhcolknbbdajilgpficniedhcfahc", frameId:0, tab:{id:7}}, () => {});
  assert.equal((await running).reason, "user_cancelled");
  assert.equal((await go("page_read")).error, "UserCancelled");
  assert.equal((await go("page_tab")).error, "UserCancelled", "opening the page again is refused once");
});

test("a command without a pin is as before", async () => {
  const {f, plain} = await pinned(URL_B);
  assert.equal((await plain("page_hover", {document:"doc-7", ref:"1.0"})).ok, true);
  assert.deepEqual(JSON.parse(JSON.stringify(f.ran.find(r => r.func === "pageHover").args)), ["1.0"]);
  assert.equal(f.ran.some(r => r.func === "pagePin"), false);
  assert.equal((await plain("page_type_at", {document:"doc-7", ...POINT, text:"hi"})).ok, true);
  assert.equal(cdpSteps(f).includes("Input.insertText"), true);
});

test("the guard function serializes alone", async () => {
  // Chrome runs the source text; a name from outside it would throw there.
  const {f} = await pinned();
  const page = vm.createContext({location:{href:URL_A}});
  for (const func of ["pagePin", "pageGuard"]) {
    const alone = vm.runInContext("(" + f.ctx.TrustyPin[func] + ")", page);
    assert.doesNotThrow(() => alone(func === "pagePin" ? URL_A : null), func);
  }
});
