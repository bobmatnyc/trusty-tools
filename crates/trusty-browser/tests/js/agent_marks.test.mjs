// #12983: where the agent works: its tab group, the working banner and the pointer at each click or type.
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {READ, codeFixture, connectGrant, plain, settle} from "./fixture.mjs";

const contentSource = await readFile(new URL("../../extension/indicator_content.js", import.meta.url), "utf8");

// A fake tabs.create: the new tab is 12 on `url`'s origin, in window 1.
const opens = f => {
  f.chrome.tabs.create = async ({url}) => {
    f.tabs.set(12, {doc:"doc-12", origin:new URL(url).origin, title:"New"});
    return {id:12, windowId:1};
  };
};
const read = (f, grant, tab) => f.command("page_read", {grant, tab, document:"doc-" + tab, ...READ});
const groupOf = (f, tab) => f.groups.get(f.tabs.get(tab).group);

test("the agent's tabs share one titled group per window", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  opens(f);
  const opened = await f.command("page_open_tab", {grant, url:"https://a.test/x"});
  assert.equal(opened.ok, true, JSON.stringify(opened));
  assert.deepEqual({...groupOf(f, 12)}, {id:101, windowId:1, title:"trusty-browser", color:"orange"});
  // A tab the user had open joins the same group once the agent acts on it.
  assert.equal((await read(f, grant, 7)).ok, true);
  assert.equal(f.tabs.get(7).group, 101);
  // Looking at a tab is not working in it.
  assert.equal((await f.command("page_tab", {grant, tab:8})).ok, true);
  assert.equal(f.tabs.get(8).group, undefined);
  // Another window gets its own group.
  f.tabs.get(9).window = 2;
  assert.equal((await read(f, grant, 9)).ok, true);
  assert.equal(groupOf(f, 9).windowId, 2);
  assert.deepEqual([...f.groups.values()].map(g => [g.windowId, g.title]), [[1, "trusty-browser"], [2, "trusty-browser"]]);
});

test("a group the user removed is made again and a refused grouping never fails the op", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  await read(f, grant, 7);
  // The user ungroups the tab; Chrome drops the empty group.
  f.groups.clear();
  f.tabs.get(7).group = -1;
  assert.equal((await read(f, grant, 7)).ok, true);
  assert.equal(groupOf(f, 7).title, "trusty-browser");
  // A popup window refuses grouping and a pinned tab is left pinned; both ops still succeed.
  f.tabs.get(8).windowType = "popup";
  f.tabs.get(9).pinned = true;
  for (const tab of [8, 9]) {
    assert.equal((await read(f, grant, tab)).ok, true);
    assert.equal(f.tabs.get(tab).group, undefined);
  }
  // An extension without the tabGroups permission has no chrome.tabGroups.
  delete f.chrome.tabGroups;
  f.tabs.get(7).group = -1;
  assert.equal((await read(f, grant, 7)).ok, true);
});

// The messages the content script got, as [action, tab, document].
const seen = f => f.marks.map(m => [m.action, m.tab, m.document]);
// Tab 7 answers pageView and Page.captureScreenshot; `concealed` records, per capture, whether the marks were hidden.
const viewable = f => {
  const metrics = {css_width:800, css_height:600, device_pixel_ratio:2, scroll_x:0, scroll_y:40};
  f.tabs.get(7).result = {ok:true, region:null, metrics};
  f.chrome.tabs.getZoom = async () => 1;
  const concealed = [], send = f.chrome.debugger.sendCommand;
  f.chrome.debugger.sendCommand = async (d, method, params) => {
    if (method === "Page.captureScreenshot") {
      concealed.push(f.marks.findLast(m => m.action === "conceal")?.on === true);
      return {data:"iVBORw0KGgo="};
    }
    return send(d, method, params);
  };
  return concealed;
};

test("the banner shows while the agent works and leaves when its grant ends", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  assert.equal((await read(f, grant, 7)).ok, true);
  assert.deepEqual(plain(f.injected.map(i => [i.tab, i.files])), [[7, ["indicator_content.js"]]]);
  const shown = f.marks.find(m => m.action === "show");
  assert.deepEqual({...shown}, {tab:7, document:"doc-7", type:"trusty-control-indicator", action:"show", claim:grant,
    workflow:"agent", ttl_ms:60000});
  // A screenshot is taken with the marks hidden, and they show again after it.
  const concealed = viewable(f);
  const shot = await f.command("page_screenshot", {grant, tab:7, document:"doc-7"});
  assert.equal(shot.ok, true, JSON.stringify(shot));
  assert.deepEqual(concealed, [true]);
  assert.equal(f.marks.findLast(m => m.action === "conceal").on, false);
  // grant_end ends the work: the banner is cleared in the tab it marked.
  await f.end(grant, true);
  assert.deepEqual(seen(f).at(-1), ["clear", 7, "doc-7"]);
});

test("the banner comes back after the tab navigates and leaves with the native link", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  await read(f, grant, 7);
  const r = await f.command("page_navigate", {grant, tab:7, url:"https://a.test/next"});
  assert.equal(r.ok, true, JSON.stringify(r));
  await settle();
  const next = f.tabs.get(7).doc;
  assert.notEqual(next, "doc-7");
  assert.deepEqual(seen(f).filter(([action]) => action === "show").at(-1), ["show", 7, next]);
  // The native link closes: every banner goes.
  f.native.onDisconnect.fire();
  await settle();
  assert.deepEqual(seen(f).at(-1), ["clear", 7, next]);
});

test("a page the extension cannot draw on is skipped and the op succeeds", async () => {
  const f = await codeFixture({tabs:{7:{origin:"chrome://settings", title:"Settings", active:true}}});
  const {grant} = await connectGrant(f);
  const r = await f.command("page_reload", {grant, tab:7});
  assert.equal(r.ok, true, JSON.stringify(r));
  assert.deepEqual([f.injected, f.marks], [[], []]);
});

// A minimal DOM for indicator_content.js: elements with style, attributes, children and a shadow root.
function contentPage() {
  const node = tag => ({tagName:tag, children:[], attrs:{}, parent:null, textContent:"", className:"",
    style:{cssText:"", props:{}, setProperty(k, v, p) { this.props[k] = [v, p]; }},
    setAttribute(k, v) { this.attrs[k] = String(v); },
    append(...kids) { for (const k of kids) { k.parent = this; this.children.push(k); } },
    remove() { if (this.parent) this.parent.children = this.parent.children.filter(c => c !== this); this.parent = null; },
    get isConnected() { let n = this; while (n.parent || n.host) n = n.parent || n.host; return n === document.documentElement; },
    attachShadow({mode}) { this.shadow = {...node("#shadow-root"), mode, host:this}; return this.shadow; }});
  const document = {documentElement:node("html"), createElement:node};
  const timers = new Map();
  let serial = 0, listener;
  const ctx = vm.createContext({document, chrome:{runtime:{id:"ext", onMessage:{addListener(fn) { listener = fn; }}}},
    setTimeout:(fn, ms) => { timers.set(++serial, {fn, ms}); return serial; }, clearTimeout:t => timers.delete(t)});
  ctx.window = ctx.top = ctx;
  vm.runInContext(contentSource, ctx);
  const send = message => {
    let out;
    listener({type:"trusty-control-indicator", ...message}, {id:"ext"}, r => { out = r; });
    return out;
  };
  return {document, timers, send, hosts:() => document.documentElement.children};
}

test("the content banner sits in a closed shadow root and takes no pointer events", () => {
  const page = contentPage();
  const show = {action:"show", claim:"g-1", workflow:"agent", ttl_ms:60000};
  assert.deepEqual(plain(page.send(show)), {shown:true});
  const [host] = page.hosts();
  assert.match(host.style.cssText, /pointer-events: none !important/);
  assert.match(host.style.cssText, /border: 3px solid #B7410E !important/);
  assert.equal(host.shadow.mode, "closed");
  const [style, banner] = host.shadow.children;
  assert.match(style.textContent, /div \{ all: initial; pointer-events: none; \}/);
  assert.equal(banner.attrs.role, "status");
  assert.match(banner.textContent, /An agent is working in this tab/);
  // The next op under the same claim keeps the banner and restarts its timer.
  page.send(show);
  assert.deepEqual([page.hosts().length, page.hosts()[0], page.timers.size], [1, host, 1]);
  page.send({action:"conceal", on:true});
  assert.deepEqual(host.style.props.display, ["none", "important"]);
  page.send({action:"conceal", on:false});
  assert.deepEqual(host.style.props.display, ["block", "important"]);
  // Another claim's clear leaves it; its own clear removes it; the TTL removes a later one.
  page.send({action:"clear", claim:"g-2"});
  assert.equal(page.hosts().length, 1);
  page.send({action:"clear", claim:"g-1"});
  assert.equal(page.hosts().length, 0);
  page.send(show);
  for (const {fn} of [...page.timers.values()]) fn();
  assert.equal(page.hosts().length, 0);
});

test("each click and type-into shows the pointer at its point before the input", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  viewable(f);
  // The order of pointer messages and input events.
  const order = [], message = f.chrome.tabs.sendMessage, cmd = f.chrome.debugger.sendCommand;
  f.chrome.tabs.sendMessage = async (tab, m, o) => {
    if (m.action === "point") order.push(["point", m.x, m.y, m.claim]);
    return message(tab, m, o);
  };
  f.chrome.debugger.sendCommand = async (d, method, params) => {
    if (method.startsWith("Input.") && params?.type !== "mouseMoved") order.push([method]);
    return cmd(d, method, params);
  };
  const base = {grant, tab:7, document:"doc-7"};
  const at = {...base, x:150, y:80, metrics:{css_width:800, css_height:600, device_pixel_ratio:2, zoom:1, scroll_x:0,
    scroll_y:40}, dialog:"dismiss"};
  f.tabs.get(7).byFunc = {pageTarget:{ok:true, x:10, y:20}, pageFocus:{ok:true}, pageKeys:{ok:true}};
  for (const [op, req] of [["page_click", {...base, ref:"1.0", dialog:"dismiss"}], ["page_click_at", at],
    ["page_type_at", {...at, text:"x"}], ["page_type", {...base, ref:"1.0", text:"x"}]]) {
    const r = await f.command(op, req);
    assert.equal(r.ok, true, op + " " + JSON.stringify(r));
  }
  assert.deepEqual(order, [
    ["point", 10, 20, grant], ["Input.dispatchMouseEvent"], ["Input.dispatchMouseEvent"],
    ["point", 150, 80, grant], ["Input.dispatchMouseEvent"], ["Input.dispatchMouseEvent"],
    ["point", 150, 80, grant], ["Input.dispatchMouseEvent"], ["Input.dispatchMouseEvent"], ["Input.insertText"],
    ["point", 10, 20, grant]]);
});

test("the content pointer marks the point for a second and only under the shown claim", () => {
  const page = contentPage();
  page.send({action:"show", claim:"g-1", workflow:"agent", ttl_ms:60000});
  const root = page.hosts()[0].shadow, timer = page.timers.size;
  assert.deepEqual(plain(page.send({action:"point", claim:"g-2", x:5, y:6})), {shown:false});
  assert.deepEqual(plain(page.send({action:"point", claim:"g-1", x:150, y:80})), {shown:true});
  const drawn = root.children.slice(2);
  assert.deepEqual(drawn.map(m => [m.className, m.style.cssText]),
    [["ring", "left: 150px; top: 80px;"], ["pointer", "left: 150px; top: 80px;"]]);
  // The stylesheet keeps both out of hit testing, and they go after POINT_MS.
  assert.match(root.children[0].textContent, /\.ring \{[^}]*position: fixed/);
  const [, gone] = [...page.timers].at(-1);
  assert.equal(gone.ms, 1000);
  assert.equal(page.timers.size, timer + 1);
  gone.fn();
  assert.equal(root.children.length, 2);
});
