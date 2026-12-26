// #12983: where the agent works: its tab group, the working banner and the pointer at each click or type.
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {READ, codeFixture, connectGrant, plain, settle} from "./fixture.mjs";

const contentSource = await readFile(new URL("../../extension/indicator_content.js", import.meta.url), "utf8");

// A fake tabs.create: each new tab takes the next id from 12 on `url`'s origin, in window `f.newWindow` (1);
// `f.newTab` sets extra fields on it, such as a popup `windowType`.
const opens = f => {
  let next = 12;
  f.chrome.tabs.create = async ({url}) => {
    const id = next++, window = f.newWindow ?? 1;
    f.tabs.set(id, {doc:"doc-" + id, origin:new URL(url).origin, title:"New", window, ...f.newTab});
    return {id, windowId:window};
  };
};
const open = async (f, grant) => {
  const r = await f.command("page_open_tab", {grant, url:"https://a.test/x"});
  assert.equal(r.ok, true, JSON.stringify(r));
  return r.result.tab;
};
const read = (f, grant, tab) => f.command("page_read", {grant, tab, document:"doc-" + tab, ...READ});
const groupOf = (f, tab) => f.groups.get(f.tabs.get(tab).group);

test("the agent's tabs share one titled group per window", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  opens(f);
  assert.equal(await open(f, grant), 12);
  assert.deepEqual({...groupOf(f, 12)}, {id:101, windowId:1, title:"trusty-browser", color:"orange"});
  // A second tab the agent opens in the window joins the same group.
  assert.equal(await open(f, grant), 13);
  assert.equal(f.tabs.get(13).group, 101);
  // Looking at a tab is not working in it.
  assert.equal((await f.command("page_tab", {grant, tab:8})).ok, true);
  assert.equal(f.tabs.get(8).group, undefined);
  // A tab opened in another window gets that window's own group.
  f.newWindow = 2;
  const other = await open(f, grant);
  assert.equal(groupOf(f, other).windowId, 2);
  assert.deepEqual([...f.groups.values()].map(g => [g.windowId, g.title]), [[1, "trusty-browser"], [2, "trusty-browser"]]);
});

// #12983 AC3: "A tab the user already had open is not moved."
test("a tab the user had open keeps its own group while the agent acts on it", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  opens(f);
  await open(f, grant);
  // Tab 7 sits in the user's own group, tab 8 in none, tab 9 is pinned.
  f.groups.set(50, {id:50, windowId:1, title:"Work", color:"blue"});
  f.tabs.get(7).group = 50;
  f.tabs.get(9).pinned = true;
  for (const tab of [7, 8, 9]) assert.equal((await read(f, grant, tab)).ok, true);
  assert.equal(f.tabs.get(7).group, 50);
  assert.deepEqual({...f.groups.get(50)}, {id:50, windowId:1, title:"Work", color:"blue"});
  assert.equal(f.tabs.get(8).group, undefined);
  assert.equal(f.tabs.get(9).group, undefined);
  assert.equal(f.tabs.get(9).pinned, true);
  // The banner still shows in each user tab the agent acted on.
  const shown = new Set(f.marks.filter(m => m.action === "show").map(m => m.tab));
  for (const tab of [7, 8, 9]) assert.ok(shown.has(tab), `no banner in tab ${tab}`);
});

test("a group the user removed is made again and a refused grouping never fails the op", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  opens(f);
  await open(f, grant);
  // The user ungroups the tab; Chrome drops the empty group. The next tab the agent opens makes it again.
  f.groups.clear();
  f.tabs.get(12).group = -1;
  const again = await open(f, grant);
  assert.equal(groupOf(f, again).title, "trusty-browser");
  assert.equal(f.tabs.get(12).group, -1);
  // A tab opened in a popup window refuses grouping, and again after the retry; the op still succeeds.
  f.newTab = {windowType:"popup"};
  const pending = open(f, grant);
  await settle();
  fire(f, 300);
  const popup = await pending;
  assert.equal(f.tabs.get(popup).group, undefined);
  // An extension without the tabGroups permission has no chrome.tabGroups.
  f.newTab = {};
  delete f.chrome.tabGroups;
  await open(f, grant);
});

// Runs, once, every fake timer set for `ms`.
const fire = (f, ms) => {
  for (const [key, t] of [...f.timers]) if (t.ms === ms) { f.timers.delete(key); t.fn(); }
};

test("a grouping Chrome refuses once is tried again and the tab ends grouped", {timeout:5000}, async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  opens(f);
  const real = f.chrome.tabs.group;
  let calls = 0;
  f.chrome.tabs.group = async props => {
    if (++calls === 1) throw new Error("Tabs cannot be edited right now (user may be dragging a tab).");
    return real(props);
  };
  const opened = f.command("page_open_tab", {grant, url:"https://a.test/x"});
  await settle();
  fire(f, 300);
  assert.equal((await opened).ok, true);
  assert.equal(calls, 2);
  assert.equal(groupOf(f, 12)?.title, "trusty-browser");
});

test("a grouping that never answers does not hold the next page_open_tab", {timeout:5000}, async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  opens(f);
  const real = f.chrome.tabs.group;
  let calls = 0;
  f.chrome.tabs.group = props => ++calls === 1 ? new Promise(() => {}) : real(props);
  const first = f.command("page_open_tab", {grant, url:"https://a.test/x"});
  const second = f.command("page_open_tab", {grant, url:"https://a.test/y"});
  await settle();
  // The hung call's bound runs out; the next tab is grouped and both ops answer.
  fire(f, 1500);
  const [a, b] = await Promise.all([first, second]);
  assert.deepEqual([a.ok, b.ok], [true, true]);
  assert.equal(groupOf(f, 13)?.title, "trusty-browser");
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
    workflow:"agent", ttl_ms:60000, concealed:false});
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

test("a refused or unanswered conceal still returns the capture", {timeout:5000}, async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  assert.equal((await read(f, grant, 7)).ok, true);
  const concealed = viewable(f), send = f.chrome.tabs.sendMessage;
  // The claimed document has no listener (a navigation before the banner came back): Chrome refuses the message.
  let hide = () => Promise.reject(new Error("Could not establish connection. Receiving end does not exist."));
  f.chrome.tabs.sendMessage = (tab, message, options) =>
    message.action === "conceal" && message.on ? hide() : send(tab, message, options);
  const refused = await f.command("page_screenshot", {grant, tab:7, document:"doc-7"});
  assert.equal(refused.ok, true, JSON.stringify(refused).slice(0, 300));
  assert.equal(refused.result.data, "iVBORw0KGgo=");
  // The listener never answers: the conceal's bound runs out and the capture is still taken.
  hide = () => new Promise(() => {});
  const pending = f.command("page_screenshot", {grant, tab:7, document:"doc-7"});
  await settle();
  fire(f, 1500);
  const hung = await pending;
  assert.equal(hung.ok, true, JSON.stringify(hung).slice(0, 300));
  assert.deepEqual(concealed, [false, false]);
  assert.equal(f.marks.findLast(m => m.action === "conceal").on, false);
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
    on:{}, addEventListener(name, fn) { this.on[name] = fn; },
    getBoundingClientRect:() => ({left:300, right:500, top:6, bottom:30}),
    remove() { if (this.parent) this.parent.children = this.parent.children.filter(c => c !== this); this.parent = null; },
    get isConnected() { let n = this; while (n.parent || n.host) n = n.parent || n.host; return n === document.documentElement; },
    attachShadow({mode}) { this.shadow = {...node("#shadow-root"), mode, host:this}; return this.shadow; }});
  const document = {documentElement:node("html"), createElement:node};
  const timers = new Map(), sent = [], watchers = new Set();
  class MutationObserver {
    constructor(fn) { this.fn = fn; }
    observe() { watchers.add(this); }
    disconnect() { watchers.delete(this); }
  }
  let serial = 0, listener;
  const ctx = vm.createContext({document, MutationObserver, chrome:{runtime:{id:"ext", sendMessage:async m => { sent.push(m); }, onMessage:{addListener(fn) { listener = fn; }}}},
    setTimeout:(fn, ms) => { timers.set(++serial, {fn, ms}); return serial; }, clearTimeout:t => timers.delete(t)});
  ctx.window = ctx.top = ctx;
  vm.runInContext(contentSource, ctx);
  const send = message => {
    let out;
    listener({type:"trusty-control-indicator", ...message}, {id:"ext"}, r => { out = r; });
    return out;
  };
  const mutated = () => { for (const w of [...watchers]) w.fn(); };
  return {ctx, document, timers, send, sent, watchers, mutated, hosts:() => document.documentElement.children};
}

test("the content banner sits in a closed shadow root and only its button takes pointer events", () => {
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
  // #12983: the Cancel button, and nothing else.
  assert.deepEqual(banner.children.map(c => c.tagName), ["button"]);
  assert.match(banner.children[0].style.cssText, /pointer-events: auto/);
  assert.equal(style.textContent.includes("pointer-events: auto"), false);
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

const SHOW = {action:"show", claim:"g-1", workflow:"agent", ttl_ms:60000};
const event = more => ({clientX:410, clientY:18, preventDefault() { this.prevented = true; }, stopPropagation(){}, ...more});

test("only a trusted click on the button sends the cancel", () => {
  const page = contentPage();
  page.send(SHOW);
  const [cancel] = page.hosts()[0].shadow.children[1].children;
  cancel.on.click(event({isTrusted:false}));
  assert.deepEqual(page.sent, []);
  cancel.on.click(event({isTrusted:true}));
  assert.deepEqual(plain(page.sent), [{type:"trusty-cancel", x:410, y:18}]);
  // The press takes neither the page's focus nor its selection, and no Tab key reaches the button.
  const down = event();
  cancel.on.mousedown(down);
  assert.deepEqual([down.prevented, cancel.attrs.tabindex], [true, "-1"]);
});

test("the banner moves away from the agent's next click point and only from there", () => {
  const page = contentPage();
  page.send(SHOW);
  const [, banner] = page.hosts()[0].shadow.children;
  const point = (x, y) => page.send({action:"point", claim:"g-1", x, y});
  point(400, 300);
  assert.equal(banner.className, "banner");
  point(410, 18);
  assert.equal(banner.className, "banner low");
  point(410, 18);
  assert.equal(banner.className, "banner");
});

test("marks the page removed come back a bounded number of times", () => {
  const page = contentPage();
  page.send(SHOW);
  const [host] = page.hosts();
  for (let i = 0; i < 9; i++) {
    host.remove();
    page.mutated();
    assert.equal(page.hosts().length, i < 5 ? 1 : 0, String(i));
  }
  page.send(SHOW);
  assert.equal(page.hosts().length, 1, "the next op draws no banner");
  page.send({action:"clear", claim:"g-1"});
  assert.deepEqual([page.hosts().length, page.watchers.size, page.ctx.trustyOverlay], [0, 0, null]);
});

// #12983: one button under the overlay, which every hit test meets first. The checks run as Chrome injects them.
function underOverlay(shown) {
  const host = {id:"host", contains:n => n === host};
  const clicks = [];
  const document = {activeElement:null, elementsFromPoint:() => shown ? [host, el, body] : [el, body],
    elementFromPoint:() => document.elementsFromPoint()[0]};
  const view = {origin:"https://a.test", innerWidth:800, innerHeight:600, frameElement:null, document,
    getComputedStyle:() => ({paddingLeft:"0px", paddingTop:"0px"})};
  document.defaultView = view;
  const make = (localName, parent) => {
    const n = {nodeType:1, localName, type:"text", ownerDocument:document, parentNode:parent, parentElement:parent,
      isConnected:true, isContentEditable:false, getAttribute:() => null, getRootNode:() => document,
      contains:x => x === n, scrollIntoView(){}, click:() => clicks.push(localName), closest:() => null,
      getBoundingClientRect:() => ({left:300, top:6, right:500, bottom:30, width:200, height:24})};
    return n;
  };
  const body = make("body", null), el = make("input", body);
  document.activeElement = el;
  const world = {document, location:{href:"https://a.test/"}, innerWidth:800, innerHeight:600, trustyOverlay:shown ? host : null,
    TrustyPageRead:{nodeOf:() => el}, Number, trustyPageRefs:undefined};
  world.globalThis = world;
  return {world, clicks, el, run:(func, args) => vm.runInNewContext(`(${func})(...args)`, {...world, args})};
}

test("the page checks look past the marks: the same answers with and without the overlay", async () => {
  const readSource = await readFile(new URL("../../extension/pages_read.js", import.meta.url), "utf8");
  const [covered] = readSource.match(/function covered\(el\) \{[\s\S]*?\n    \}/);
  const answers = [];
  for (const shown of [false, true]) {
    const page = underOverlay(shown), f = await codeFixture(), {grant} = await connectGrant(f);
    const seen = {covered:vm.runInNewContext(`(${covered})(args)`, {...page.world, args:page.el})};
    f.tabs.get(7).byFunc = {pageTarget:{ok:true, x:400, y:18}, pageView:{ok:true, metrics:{css_width:800, css_height:600,
      device_pixel_ratio:1, scroll_x:0, scroll_y:0}},
      pageFocus:(func, args) => seen.focus = plain(page.run(func, args)),
      pageScriptClick:(func, args) => seen.click = plain(page.run(func, args))};
    f.chrome.tabs.getZoom = async () => 1;
    const base = {grant, tab:7, document:"doc-7"};
    const typed = await f.command("page_type_at", {...base, x:400, y:18, dialog:"dismiss", text:"x",
      metrics:{css_width:800, css_height:600, device_pixel_ratio:1, zoom:1, scroll_x:0, scroll_y:0}});
    f.chrome.debugger.attach = async () => { throw new Error("Cannot access a chrome-extension:// URL"); };
    const clicked = await f.command("page_click", {...base, ref:"1.0"});
    answers.push({...seen, typed:typed.ok, clicked:clicked.result?.path, clicks:page.clicks});
  }
  assert.deepEqual(answers[0], {covered:false, focus:{ok:true}, click:{ok:true}, typed:true, clicked:"script", clicks:["input"]});
  assert.deepEqual(answers[1], answers[0]);
});

test("the ref's click point is found under the marks", async () => {
  const source = await readFile(new URL("../../extension/pages.js", import.meta.url), "utf8");
  const [loop] = source.match(/const atPoint = [\s\S]*?return \{error:"Obscured"\};/);
  const at = shown => {
    const page = underOverlay(shown);
    return vm.runInNewContext(`((el) => { ${loop} return "hit"; } })(el)`,
      {...page.world, el:page.el});
  };
  assert.deepEqual([at(false), at(true)], ["hit", "hit"]);
});

test("the agent's own trusted click on the button cancels nothing and is not reported as done", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  // The banner did not move away: each release of the agent's click also presses Cancel.
  const cmd = f.chrome.debugger.sendCommand;
  const cancel = at => f.chrome.runtime.onMessage.fire({type:"trusty-cancel", ...at},
    {id:"jabfhcolknbbdajilgpficniedhcfahc", frameId:0, tab:{id:7}}, () => {});
  f.chrome.debugger.sendCommand = async (d, method, params) => {
    if (params?.type === "mouseReleased") cancel({x:params.x, y:params.y});
    return cmd(d, method, params);
  };
  const r = await f.command("page_click", {grant, tab:7, document:"doc-7", ref:"1.0"});
  assert.equal(r.error, "Obscured", JSON.stringify(r));
  assert.equal(f.ctx.TrustyCancel.blocked(7), false);
  // The user's press elsewhere on the button, or there after a while, does cancel.
  await cancel({x:60, y:20});
  assert.equal(f.ctx.TrustyCancel.blocked(7), true);
});

test("marks that cannot be drawn change no answer", async () => {
  const run = async broken => {
    const f = await codeFixture(), {grant} = await connectGrant(f), exec = f.chrome.scripting.executeScript;
    if (broken) f.chrome.scripting.executeScript = async o => { if (o.files) throw new Error("refused"); return exec(o); };
    const base = {grant, tab:7, document:"doc-7"}, out = [];
    for (const [op, req] of [["page_read", {...base, ...READ}], ["page_click", {...base, ref:"1.0"}],
      ["page_press", {...base, ref:"1.0", key:"a", modifiers:[]}], ["page_reload", {grant, tab:7}]]) out.push(await f.command(op, req));
    assert.equal(f.marks.length > 0, !broken);
    return out;
  };
  const [drawn, refused] = [await run(false), await run(true)];
  assert.ok(drawn.every(r => r.ok), JSON.stringify(drawn));
  assert.deepEqual(refused, drawn);
});
