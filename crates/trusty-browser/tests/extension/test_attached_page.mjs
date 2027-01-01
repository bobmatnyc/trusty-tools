// #14813: a lease fixed to the page the owner attached, against real Chromium.
// Why: a single-page site changes its address without a new document, and what the injected functions and Chrome's
//   trusted input then do cannot be shown on a fake browser.
// What: opens attached_page.html, reads it under a pin and then: every allowed op is refused after a route change and
//   the page gets nothing; a change between the worker's last check and the trusted press is stopped inside the page;
//   typing ends at the key that left the page; the user's Cancel still works while the guard stands; a page that
//   navigates during a capture gives no result.
// Run: node --test crates/trusty-browser/tests/extension/test_attached_page.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {ASK, BUTTON} from "./lib/cancel_under.mjs";
import {PRELUDE} from "./lib/cancel_live.mjs";
import {OPEN, sleep, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/attached_page.html", import.meta.url));
const FRONT = "async tab => { await chrome.tabs.update(tab, {active:true}); await new Promise(done => setTimeout(done, 500)); }";
// Runs in the page's own world: goes to a route, arms the leaving key, or empties and returns the log.
const IN_PAGE = `async ({tab, what, arg}) => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[what, arg ?? null],
  func:(what, arg) => {
    if (what === "go") return go(arg);
    if (what === "arm") { window.armed = true; keys = 0; return null; }
    if (what === "away") { location.href = arg; return null; }
    const field = document.getElementById("field");
    if (what === "reset") { log.length = 0; field.value = "before"; return null; }
    return {log:[...log], field:field.value, editor:document.getElementById("editor").textContent,
      pick:document.getElementById("pick").value, scroll:scrollY};
  }}))[0].result`;
const HERE = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => location.href}))
  .map(hit => ({document:hit.documentId, url:hit.result}))[0]`;
const VIEW = `async tab => ({...(await chrome.scripting.executeScript({target:{tabId:tab}, func:() => ({css_width:innerWidth,
  css_height:innerHeight, device_pixel_ratio:devicePixelRatio, scroll_x:scrollX, scroll_y:scrollY})}))[0].result,
  zoom:await chrome.tabs.getZoom(tab)})`;

// The page in front, read under its pin. `ask` runs an op under the pin; `ref` names an element by its id.
async function attached(run, url) {
  const {tab} = await run(OPEN, url);
  await run(FRONT, tab);
  const pin = await run(HERE, tab);
  const ask = (op, fields = {}) => run(ASK, {op, tab, ...(["page_tab"].includes(op) ? {} : {document:pin.document}), pin, ...fields});
  const page = (what, arg) => run(IN_PAGE, {tab, what, arg});
  const seen = await ask("page_read", {scope_ref:null, max_chars:50000, viewport_only:false, include_text:true, attributes:true});
  assert.equal(seen.ok, true, JSON.stringify(seen));
  const ref = id => seen.result.elements.find(e => e.id === id)?.ref;
  return {tab, pin, ask, page, ref, url};
}
// Every op of the list, with arguments that would change this page.
const everyOp = (ref, metrics) => ({
  page_tab:{},
  page_read:{scope_ref:null, max_chars:50000, viewport_only:false, include_text:true},
  page_find:{role:"button", name:null, text:null, within_ref:null, limit:5}, page_screenshot:{},
  page_timing:{kinds:["paint"], window_ms:0, max_entries:5, focus_emulation:false},
  page_capture_network:{window_ms:0, until:"window", include_bodies:false, url_filter:null, max_body_bytes:1000, reload:false},
  page_console_read:{window_ms:0, max_entries:10, reload:false}, page_dom:{cursor:null, max_chars:50000},
  page_click:{ref:ref("save"), dialog:"dismiss"}, page_hover:{ref:ref("save")}, page_type:{ref:ref("field"), text:"typed"},
  page_replace_text:{ref:ref("editor"), find:"old", replace:"new", occurrence:null},
  page_press:{ref:ref("save"), key:"Enter", modifiers:[]}, page_scroll:{to:"down", ref:null, wait_ms:0},
  page_select:{ref:ref("pick"), value:"b"}, page_upload:{ref:ref("file"), files:[{name:"a.txt", type:"text/plain", data:"aGk="}]},
  page_drag:{ref:ref("drag"), target:ref("drop")},
  page_click_at:{x:380, y:134, metrics, dialog:"dismiss"}, page_type_at:{x:380, y:174, metrics, dialog:"dismiss", text:"typed"},
});

test("click, type and every other op are refused after a route change, and the page gets nothing", {timeout:120000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const p = await attached(run, url), ops = everyOp(p.ref, await run(VIEW, p.tab));
    const listed = await run("() => TrustyPin.OPS.filter(op => op !== 'page_capture_fetch')");
    assert.deepEqual(Object.keys(ops).sort(), listed.sort());
    for (const route of ["/two", "/#/two"]) {
      await p.page("reset");
      await p.page("go", route);
      const before = await p.page("log");
      for (const [op, fields] of Object.entries(ops)) {
        const got = await p.ask(op, fields);
        assert.deepEqual([got.ok, got.error], [false, "DocumentChanged"], `${op} on ${route}: ${JSON.stringify(got)}`);
        assert.equal(JSON.stringify(got).includes("two"), false, op + " names the new address");
      }
      assert.deepEqual(await p.page("log"), before, route);
      assert.equal(before.log.length, 0);
    }
    // Back on the attached address the same lease's ops run.
    await p.page("go", p.pin.url);
    for (const op of ["page_click", "page_type", "page_type_at", "page_replace_text", "page_select", "page_press", "page_drag",
      "page_hover", "page_upload", "page_click_at", "page_scroll"]) {
      const metrics = ops[op].metrics ? {metrics:await run(VIEW, p.tab)} : {};
      let got = await p.ask(op, {...ops[op], ...metrics});
      if (got.error === "StaleCapture") got = await p.ask(op, {...ops[op], metrics:await run(VIEW, p.tab)}); // #14448: the bar.
      assert.equal(got.ok, true, op + ": " + JSON.stringify(got));
    }
    const after = await p.page("log");
    assert.deepEqual([after.pick, after.editor.replace(/\s/g, " ")], ["b", "new words"]);
    assert.match(after.field, /typed/);
    assert.ok(after.log.includes("click save /") && after.log.includes("drop drop /"), JSON.stringify(after.log));
  }, {prelude:PRELUDE}));

// Changes the route just before the CDP command whose `type` is `at` reaches Chrome: after every check of the worker.
const RACE = `async ({tab, at}) => {
  const send = globalThis.__send ??= chrome.debugger.sendCommand.bind(chrome.debugger);
  globalThis.__raced = false;
  chrome.debugger.sendCommand = async (target, method, params) => {
    if (at && params?.type === at && !__raced) {
      globalThis.__raced = true;
      await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", func:() => go("/raced")});
    }
    return send(target, method, params);
  };
}`;

test("a route change just before the trusted press stops the click", {timeout:120000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const p = await attached(run, url);
    for (const [op, fields] of [["page_click", {ref:p.ref("save"), dialog:"dismiss"}], ["page_type_at", null]]) {
      await p.page("go", p.pin.url);
      // The first attach of the tab opens Chrome's bar, which moves the page.
      assert.equal((await p.ask("page_click", {ref:p.ref("drop"), dialog:"dismiss"})).ok, true);
      await sleep(1000);
      await p.page("reset");
      await run(RACE, {tab:p.tab, at:"mousePressed"});
      const got = await p.ask(op, fields ?? {x:380, y:174, metrics:await run(VIEW, p.tab), dialog:"dismiss", text:"typed"});
      await run(RACE, {tab:p.tab, at:null});
      assert.equal(got.error, "DocumentChanged", op + ": " + JSON.stringify(got));
      const seen = await p.page("log");
      assert.deepEqual(seen.log.filter(line => !line.startsWith("mouseover")), [], op);
      assert.equal(seen.field, "before", op);
    }
    // The same race without a pin is the old behaviour, which shows that the race is real.
    await p.page("go", p.pin.url);
    await p.page("reset");
    await run(RACE, {tab:p.tab, at:"mousePressed"});
    const plain = await run(ASK, {op:"page_click", tab:p.tab, document:p.pin.document, ref:p.ref("save"), dialog:"dismiss"});
    assert.equal(plain.ok, true, JSON.stringify(plain));
    assert.ok((await p.page("log")).log.includes("click save /raced"));
  }, {prelude:PRELUDE}));

test("an action that leaves the page itself says how far it came", {timeout:120000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const p = await attached(run, url);
    // A link: the click is done, and the next op is refused.
    assert.equal((await p.ask("page_click", {ref:p.ref("next"), dialog:"dismiss"})).ok, true);
    assert.equal((await p.ask("page_click", {ref:p.ref("save"), dialog:"dismiss"})).error, "DocumentChanged");
    // A control that leaves at the press: the rest of the click does not follow.
    await p.page("go", p.pin.url);
    await p.page("reset");
    const half = await p.ask("page_click", {ref:p.ref("slide"), dialog:"dismiss"});
    assert.deepEqual([half.error, half.reason], ["OutcomeUnknown", "page_moved"], JSON.stringify(half));
    assert.equal((await p.page("log")).log.some(line => line.startsWith("click")), false);
    // A field that leaves at the second key: no further character is typed.
    await p.page("go", p.pin.url);
    await p.page("reset");
    await p.page("arm");
    const typed = await p.ask("page_type", {ref:p.ref("field"), text:"abcd"});
    assert.deepEqual([typed.error, typed.reason], ["OutcomeUnknown", "page_moved"], JSON.stringify(typed));
    assert.equal((await p.page("log")).field, "a");
  }, {prelude:PRELUDE}));

test("the user's Cancel works while the guard stands on another route", {timeout:120000}, t =>
  withChromium(t, FIXTURE, async ({run, press, url}) => {
    const p = await attached(run, url);
    assert.equal((await p.ask("page_hover", {ref:p.ref("save")})).ok, true);
    await sleep(500);
    const guard = await run(`async ({tab, url}) => (await chrome.scripting.executeScript({target:{tabId:tab},
      func:TrustyPin.pageGuard, args:[url, {x:380, y:134}]}))[0].result`, {tab:p.tab, url:p.pin.url});
    assert.deepEqual(guard, {ok:true});
    await p.page("go", "/two");
    const at = await run(BUTTON, p.tab);
    assert.equal(at?.onTop, true, JSON.stringify(at));
    await press(new URL("/two", url).href, at);
    await sleep(500);
    assert.equal(await run("tab => TrustyCancel.blocked(tab)", p.tab), true, "the press reached the worker");
    assert.equal((await p.ask("page_tab")).error, "UserCancelled");
    assert.equal((await p.ask("page_tab")).error, "DocumentChanged", "and the page is still another one");
  }, {prelude:PRELUDE}));

test("a page that leaves during a capture or a read gives no result", {timeout:120000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const p = await attached(run, url), ops = everyOp(p.ref, null);
    const slow = {page_timing:{window_ms:3000}, page_capture_network:{window_ms:3000}, page_console_read:{window_ms:3000}};
    for (const [op, fields] of Object.entries(slow)) {
      await p.page("go", p.pin.url);
      const began = Date.now(), work = p.ask(op, {...ops[op], ...fields});
      await sleep(1000);
      // There and back again: each end of the capture sees the attached address.
      await p.page("go", "/two");
      await p.page("go", p.pin.url);
      const got = await work;
      assert.equal(got.error, "DocumentChanged", op + ": " + JSON.stringify(got).slice(0, 300));
      assert.ok(Date.now() - began < 2900, op + " went on after the change");
    }
    const work = p.ask("page_timing", {...ops.page_timing, window_ms:3000});
    await sleep(1000);
    await p.page("away", "/another");
    const got = await work;
    assert.equal(got.error, "DocumentChanged", JSON.stringify(got).slice(0, 300));
    await sleep(500);
    assert.equal((await p.ask("page_read", ops.page_read)).error, "DocumentChanged");
  }, {prelude:PRELUDE}));
