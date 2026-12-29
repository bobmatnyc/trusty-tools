// #12983: where the agent works: its tab group, the working banner and the pointer at each click or type.
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {READ, codeFixture, connectGrant, plain, settle} from "./fixture.mjs";
import {underOverlay} from "./overlay_page.mjs";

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
    workflow:"agent", ttl_ms:60000, concealed:false, cancel:true});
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

// #12983: what the broker sends after a select or an opened tab, and when the lease ends.
const mark = (f, grant, tab, client, project, on = true) => f.command("tab_mark", {grant, tab, client, project, on});
const shows = (f, tab) => f.marks.filter(m => m.action === "show" && m.tab === tab).map(m => [m.client, m.project]);

test("the banner names the holder of its tab only, and leaves when the tab is released", async () => {
  const f = await codeFixture(), {grant} = await connectGrant(f);
  // Selected and named: nothing is drawn before the agent works in the tab.
  await f.command("page_tab", {grant, tab:7});
  assert.equal((await mark(f, grant, 7, "claude-code", "shop")).ok, true);
  await settle();
  assert.deepEqual(f.marks, []);
  await read(f, grant, 7);
  await read(f, grant, 8);
  assert.deepEqual([shows(f, 7), shows(f, 8)], [[["claude-code", "shop"]], [[undefined, undefined]]]);
  // A banner that shows already is drawn again with the names, and so is one on the tab's next document.
  await mark(f, grant, 8, "codex", null);
  await settle();
  assert.deepEqual(shows(f, 8).at(-1), ["codex", null]);
  await f.command("page_navigate", {grant, tab:7, url:"https://a.test/next"});
  await settle();
  assert.deepEqual([f.marks.at(-1).document, shows(f, 7).at(-1)], [f.tabs.get(7).doc, ["claude-code", "shop"]]);
  // Released: the marks go at once, in that tab only.
  await mark(f, grant, 7, null, null, false);
  await settle();
  assert.deepEqual(seen(f).filter(([action]) => action === "clear"), [["clear", 7, f.tabs.get(7).doc]]);
  const count = f.marks.length;
  for (const bad of [{client:""}, {client:"x".repeat(129)}, {client:1}, {on:null}]) {
    const r = await f.command("tab_mark", {grant, tab:7, client:null, project:null, on:true, ...bad});
    assert.equal(r.error, "InvalidRequest", JSON.stringify(bad));
  }
  assert.equal(f.marks.length, count);
});

test("a banner on its way when the tab is released does not come back", async () => {
  const f = await codeFixture(), {grant} = await connectGrant(f), exec = f.chrome.scripting.executeScript;
  await read(f, grant, 7);
  let go;
  f.chrome.scripting.executeScript = async o => { if (o.files) await new Promise(done => { go = done; }); return exec(o); };
  await mark(f, grant, 7, "claude-code", "shop");
  await mark(f, grant, 7, null, null, false);
  await settle();
  go();
  await settle();
  assert.deepEqual(seen(f).map(([action]) => action), ["show", "clear"]);
});

test("the names of the last holder end at the next select, when the tab closes and with the native link", async () => {
  const ends = {
    "a select":(f, grant) => f.command("page_tab", {grant, tab:7}),
    "a closed tab":f => f.chrome.tabs.onRemoved.fire(7),
    "the link":async f => { f.native.onDisconnect.fire(); await settle(); }};
  for (const [what, end] of Object.entries(ends)) {
    const f = await codeFixture(), {grant} = await connectGrant(f);
    await mark(f, grant, 7, "claude-code", "shop");
    await end(f, grant);
    await f.ctx.TrustyControlIndicator.working(7, grant);
    assert.deepEqual(shows(f, 7), [[undefined, undefined]], what);
  }
});

test("a page the extension cannot draw on is skipped and the op succeeds", async () => {
  const f = await codeFixture({tabs:{7:{origin:"chrome://settings", title:"Settings", active:true}}});
  const {grant} = await connectGrant(f);
  const r = await f.command("page_reload", {grant, tab:7});
  assert.equal(r.ok, true, JSON.stringify(r));
  assert.deepEqual([f.injected, f.marks], [[], []]);
});

// A minimal DOM for indicator_content.js: elements with style, attributes, children and a shadow root, and Chrome's
//   top layer: `page.open(node, modal)` puts a node on top as a modal dialog or full screen (everything outside the last
//   one is then inert), or as a popover; the hit test answers the topmost node that is not inert. A child of a node
//   with a shadow root, or of a video, is not drawn.
function contentPage({seals = true} = {}) {
  const layer = [], modal = [];
  const inside = (n, top) => { for (let x = n; x; x = x.parent || x.host) if (x === top) return true; return false; };
  const shut = n => n && (n.closed || n.parent?.shadow || n.parent?.tagName === "video" || shut(n.parent || n.host));
  const drop = (list, gone) => { for (const n of [...list]) if (inside(n, gone)) list.splice(list.indexOf(n), 1); };
  const under = n => n.children.flatMap(c => [c, ...under(c)]);
  const hit = () => layer.findLast(n => n.isConnected && !shut(n) && (!modal.length || inside(n, modal.at(-1)))) ?? document.body;
  const node = tag => ({tagName:tag, children:[], attrs:{}, parent:null, textContent:"", className:"",
    style:{cssText:"", props:{}, setProperty(k, v, p) { this.props[k] = [v, p]; }},
    setAttribute(k, v) { this.attrs[k] = String(v); },
    append(...kids) { for (const k of kids) { k.remove(); k.parent = this; this.children.push(k); } },
    matches(css) { assert.match(css, /^(dialog)?:modal$/); return modal.includes(this) && (css === ":modal" || isDialog(this)); },
    getRootNode() { let n = this; while (n.parent) n = n.parent; return n.host ? n : document; },
    showPopover() { assert.equal(layer.includes(this), false, "already open"); layer.push(this); },
    // An overlay in a shadow root is that root's hit; the document sees the root's host.
    elementFromPoint() { return hit(); }, querySelectorAll() { return under(this); },
    // Each type's listeners in order; `on.click(event)` runs those of a click.
    heard:{}, on:{}, addEventListener(name, fn) {
      (this.heard[name] ??= []).push(fn);
      this.on[name] = event => { for (const each of this.heard[name]) each(event); };
    },
    getBoundingClientRect:() => ({left:300, right:500, top:6, bottom:30}),
    remove() { drop(layer, this); drop(modal, this); if (this.parent) this.parent.children = this.parent.children.filter(c => c !== this); this.parent = null; },
    get isConnected() { let n = this; while (n.parent || n.host) n = n.parent || n.host; return n === document.documentElement; },
    attachShadow({mode}) { this.shadow = Object.assign(node("#shadow-root"), {mode, host:this}); return this.shadow; }});
  const document = {documentElement:node("html"), createElement:node, hidden:false,
    querySelectorAll:() => under(document.documentElement),
    elementFromPoint() { let n = hit(); while (n?.getRootNode() !== document) n = n.getRootNode().host; return n; }};
  // A canvas with 6 pixels a character: `drawn` holds [text, x, width] since it was last emptied, `fonts` each font set, `open` each
  //   text drawn while a script could read the canvas back. As in Chrome, drawing with a filter in the current colour
  //   ends that until the size is set again; `seals`: whether this Chrome does so.
  const canvas = () => {
    const made = node("canvas"), drawn = [], fonts = [], open = [];
    let clean = true;
    const pen = {scale() {}, filter:"none", clearRect() {}, fillRect() { if (seals && /currentcolor/.test(this.filter)) clean = false; },
      getImageData() { if (!clean) throw Object.assign(new Error("tainted"), {name:"SecurityError"}); return {data:[0, 0, 0, 0]}; },
      measureText:text => ({width:6 * [...text].length}), set font(font) { fonts.push(font); },
      fillText(text, x) { assert.equal(this.filter, "none"); if (clean) open.push(text); drawn.push([text, x, 6 * [...text].length]); }};
    let width = 300;
    Object.defineProperty(made, "width", {get:() => width, set(to) { width = to; drawn.length = 0; clean = true; }});
    return Object.assign(made, {drawn, fonts, open, getContext:kind => kind === "2d" ? pen : null});
  };
  document.createElement = tag => tag === "canvas" ? canvas() : node(tag);
  document.body = node("body");
  document.documentElement.append(document.body);
  const timers = new Map(), sent = [], looks = new Set(), early = new Map();
  let serial = 0, listener;
  const ctx = vm.createContext({document, setInterval:(fn, ms) => { const look = {fn, ms}; looks.add(look); return look; },
    clearInterval:look => looks.delete(look), chrome:{dom:{openOrClosedShadowRoot:n => n.shadow ?? null}, runtime:{id:"ext", sendMessage:async m => { sent.push(m); }, onMessage:{addListener(fn) { listener = fn; }}}},
    setTimeout:(fn, ms) => { timers.set(++serial, {fn, ms}); return serial; }, clearTimeout:t => timers.delete(t)});
  ctx.window = ctx.top = ctx;
  // What the content script hears first at the window, before the event goes down to its target.
  ctx.addEventListener = (type, fn, capture) => { assert.equal(capture, true); early.set(fn, type); };
  ctx.removeEventListener = (type, fn, capture) => { assert.equal(capture, true); early.delete(fn); };
  vm.runInContext(contentSource, ctx);
  const send = message => {
    let out;
    listener({type:"trusty-control-indicator", ...message}, {id:"ext"}, r => { out = r; });
    return out;
  };
  // An event of the user at `target`: the window's capture, then `target` itself. The page outside the marks gets it
  //   unless it is kept from it: `out.page`.
  const fire = (type, target, more = {}) => {
    const out = {type, isTrusted:true, isPrimary:true, button:0, pointerId:1, detail:type === "click" ? 1 : 0, clientX:410, clientY:18,
      prevented:false, page:true, stopped:false, preventDefault() { out.prevented = true; },
      stopPropagation() { out.page = false; }, stopImmediatePropagation() { out.page = false; out.stopped = true; }, ...more};
    // Outside the closed root the target of an event on the button is the root's host.
    const root = target.getRootNode?.();
    out.target = more.at ?? root?.host ?? target;
    for (const [fn, heard] of [...early]) if (heard === type && !out.stopped) fn(out);
    out.target = target;
    if (!out.stopped) target.on?.[type]?.(out);
    return out;
  };
  // One pass over the timers of at most `ms`, as time goes by.
  const wait = ms => { for (const [id, timer] of [...timers]) if (timer.ms <= ms && timers.delete(id)) timer.fn(); };
  // The next look of the content script, `n` times.
  const look = (n = 1) => { for (; n > 0; n--) for (const {fn} of [...looks]) fn(); };
  const open = (n, isModal) => { drop(layer, n); n.closed = false; layer.push(n); if (isModal) modal.push(n); };
  const close = n => { for (const list of [layer, modal]) if (list.includes(n)) list.splice(list.indexOf(n), 1); n.closed = isDialog(n); };
  const isDialog = n => n.tagName === "dialog";
  return {ctx, window:vm.runInContext("window", ctx), document, timers, early, fire, wait, send, sent, looks, look, open, close, node, layer, hit:() => document.elementFromPoint(),
    hosts:() => document.documentElement.children.filter(n => n !== document.body)};
}

// What the banner of the marks says, in the order it is drawn.
const said = host => host.shadow.children[1].children[0].drawn.map(([text]) => text).join("");

test("the content banner sits in a closed shadow root and only its button takes pointer events", () => {
  const page = contentPage();
  const show = {action:"show", claim:"g-1", workflow:"agent", ttl_ms:60000, cancel:true};
  assert.deepEqual(plain(page.send(show)), {shown:true});
  const [host] = page.hosts();
  assert.match(host.style.cssText, /pointer-events: none !important/);
  assert.match(host.style.cssText, /border: 3px solid #B7410E !important/);
  // The glow: inside the box that covers the page, so it moves nothing, and without motion.
  assert.match(host.style.cssText, /position: fixed !important;\s+inset: 0 !important/);
  assert.match(host.style.cssText, /box-shadow: inset 0 0 28px 6px rgba\(183, 65, 14, \.55\) !important/);
  assert.doesNotMatch(host.style.cssText + host.shadow.children[0].textContent, /animation|transition|@keyframes/);
  assert.equal(host.shadow.mode, "closed");
  const [style, banner] = host.shadow.children;
  assert.match(style.textContent, /div \{ all: initial; pointer-events: none; \}/);
  assert.equal(banner.attrs.role, "status");
  // #12983: the Cancel button, and nothing else.
  assert.deepEqual(banner.children.map(c => c.tagName), ["canvas", "button"]);
  assert.match(banner.children[1].style.cssText, /pointer-events: auto/);
  assert.equal(style.textContent.includes("pointer-events: auto"), false);
  assert.equal(said(host), "trusty-browser · An agent is working in this tab");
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

// #14662: after an upgrade with Chrome closed, the 0.13.1 worker injects this file and cannot take a cancel. Its show
//   message, as the indicator.js of tag trusty-browser-v0.13.1 sends it on that tag's tests/js/fixture.mjs.
const SHOW_0_13_1 = {type:"trusty-control-indicator", action:"show", claim:"g-000000000001", workflow:"agent",
  ttl_ms:60000, concealed:false};

test("a worker that does not say it can cancel gets the marks without the button, and they stay at rest", () => {
  for (const show of [SHOW_0_13_1, {...SHOW_0_13_1, cancel:false}, {...SHOW_0_13_1, cancel:"true"}]) {
    const page = contentPage(), {claim} = show;
    let tests = 0;
    page.document.elementFromPoint = () => { tests += 1; return page.document.body; };
    assert.deepEqual(plain(page.send(show)), {shown:true});
    const [host] = page.hosts(), banner = host.shadow.children[1];
    assert.deepEqual(banner.children.map(c => c.tagName), ["canvas"]);
    assert.equal(said(host), "trusty-browser · An agent is working in this tab");
    assert.match(host.style.cssText, /box-shadow: inset 0 0 28px/);
    assert.doesNotMatch(JSON.stringify(outside(host)), /pointer-events: auto/);
    // No look, no window listener, no hit test, and nothing for the page checks to look past.
    assert.deepEqual([page.looks.size, page.early.size, page.ctx.trustyOverlay ?? null], [0, 0, null]);
    // A dialog of the page, the next op and the agent's click on the banner leave the marks where they are.
    let appended = 0;
    const append = page.document.documentElement.append;
    page.document.documentElement.append = function (...kids) { appended += 1; append.apply(this, kids); };
    const dialog = page.node("dialog");
    page.document.body.append(dialog);
    page.open(dialog, true);
    page.send(show);
    page.send({action:"point", claim, x:410, y:18});
    assert.deepEqual([page.hosts()[0] === host, dialog.children.length, banner.className, appended, tests],
      [true, 0, "banner", 0, 0]);
    // Marks the page removed come back with the next op, in the document, as before.
    host.remove();
    assert.deepEqual(plain(page.send(show)), {shown:true});
    assert.deepEqual([page.hosts().length, dialog.children.length, appended], [1, 0, 1]);
    page.send({action:"conceal", on:true});
    assert.deepEqual(host.style.props.display, ["none", "important"]);
    page.send({action:"clear", claim});
    assert.equal(page.hosts().length, 0);
  }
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
  page.send({action:"show", claim:"g-1", workflow:"agent", ttl_ms:60000, cancel:true});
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

// All a page could measure or find of the marks, and the names a screen reader gets.
const outside = n => [n.tagName, n.className, n.style.cssText, n.style.props, n.textContent, n.width, n.height,
  Object.entries(n.attrs).filter(([k]) => k !== "aria-label"), (n.shadow ? n.shadow.children : n.children).map(outside)];
const labelled = page => page.hosts()[0].shadow.children[1].attrs["aria-label"];

test("the names are drawn, never written, and nothing outside them changes", () => {
  const page = contentPage(), sizes = new Set();
  page.send(SHOW);
  const [host] = page.hosts(), line = host.shadow.children[1].children[0], lead = "trusty-browser · ";
  for (const [client, project, text, label] of [
    [undefined, undefined, "An agent is working in this tab", "agent"],
    ["claude-code", "shop", "claude-code is working in shop", "claude-code is working in shop"],
    ["codex", null, "codex is working in this tab", "codex is working in this tab"],
    [null, "shop", "An agent is working in shop", "An agent is working in shop"],
    ["x".repeat(64), "y".repeat(64), null, `${"x".repeat(64)} is working in ${"y".repeat(64)}`]]) {
    assert.deepEqual(plain(page.send({...SHOW, client, project})), {shown:true});
    assert.equal(page.hosts()[0], host, "drawn anew: the page would see it");
    if (text) assert.equal(said(host), lead + text);
    assert.equal(labelled(page), "Trusty Browser is controlling this tab · " + label);
    sizes.add(JSON.stringify(outside(host)));
  }
  assert.equal(sizes.size, 1, "a name changes something outside the drawing");
  assert.doesNotMatch([...sizes][0], /claude|shop/);
  // A family the page can define would load by the letters drawn.
  assert.equal(line.textContent, "trusty-browser · An agent is working in this tab"); // Where Chrome draws no canvas.
  assert.deepEqual([...new Set(line.fonts)], ["600 12px system-ui, sans-serif"]);
});

// #12983: a page can copy our host into its own canvas; Chrome leaves out only a canvas it refuses to read back.
test("a name is drawn only on a canvas Chrome refuses to read back", () => {
  const names = {client:"claude-code", project:"shop"}, line = page => page.hosts()[0].shadow.children[1].children[0];
  const sealed = contentPage();
  for (let i = 0; i < 2; i++) sealed.send({...SHOW, ...names}); // Drawn again, the canvas is new and has to be sealed again.
  assert.match(said(sealed.hosts()[0]), /claude-code is working in shop/);
  assert.deepEqual(line(sealed).open, []);
  const bare = contentPage({seals:false});
  assert.deepEqual(plain(bare.send({...SHOW, ...names})), {shown:true});
  assert.equal(said(bare.hosts()[0]), "trusty-browser · An agent is working in this tab");
  assert.equal(labelled(bare), "Trusty Browser is controlling this tab · agent");
});

test("long and odd names are cut and stay plain text", () => {
  const page = contentPage(), room = 400 - 6 * "trusty-browser ·  is working in ".length;
  const parts = (client, project) => {
    page.send({...SHOW, client, project});
    const {drawn} = page.hosts()[0].shadow.children[1].children[0];
    const [last] = drawn.slice(-1);
    assert.ok(last[1] + last[2] <= 400, "drawn past the line");
    assert.deepEqual(drawn.map(([, x]) => x), drawn.map((_, i) => drawn.slice(0, i).reduce((sum, part) => sum + part[2], 0)));
    return [drawn[1][0], drawn[3][0]];
  };
  // The shorter name keeps its room; two long ones share it; a character is never halved.
  const [long, shop] = parts("c".repeat(64), "shop");
  assert.deepEqual([shop, long.endsWith("c…"), 6 * long.length <= room - 24], ["shop", true, true]);
  const both = parts("c".repeat(64), "😀".repeat(64));
  assert.ok(both.every(name => name.endsWith("…") && [...name].length >= 15), both.join(" "));
  assert.match(both[1], /^(😀)+…$/u);
  assert.deepEqual(parts("<b onclick=x>", "עברית"), ["<b onclick=x>", "עברית"]);
});

const SHOW = {action:"show", claim:"g-1", workflow:"agent", ttl_ms:60000, cancel:true};
const event = more => ({clientX:410, clientY:18, preventDefault() { this.prevented = true; }, stopPropagation(){}, ...more});

test("only a trusted click on the button sends the cancel", () => {
  const page = contentPage();
  page.send(SHOW);
  const cancel = cancelOf(page);
  cancel.on.click(event({isTrusted:false}));
  assert.deepEqual(page.sent, []);
  cancel.on.click(event({isTrusted:true}));
  assert.deepEqual(plain(page.sent), [{type:"trusty-cancel", x:410, y:18}]);
  // The press takes neither the page's focus nor its selection, and no Tab key reaches the button.
  const down = event();
  cancel.on.mousedown(down);
  assert.deepEqual([down.prevented, cancel.attrs.tabindex], [true, "-1"]);
});

// The button of the marks that are drawn now.
const cancelOf = page => page.ctx.trustyOverlay.host.shadow.children[1].children.at(-1);
const SENT = {type:"trusty-cancel", x:410, y:18};

test("one press sends one cancel, at its pointerdown", () => {
  const page = contentPage();
  page.send(SHOW);
  const button = cancelOf(page), sent = () => plain(page.sent.splice(0));
  for (let i = 0; i < 2; i++) {
    page.fire("pointerdown", button);
    assert.deepEqual(sent(), [SENT], "the page may close the dialog next");
    for (const type of ["mousedown", "pointerup", "mouseup", "click"]) {
      assert.equal(page.fire(type, button).page, false, type);
    }
    assert.deepEqual(sent(), [], "a second cancel of one press");
  }
  // A keyboard and a screen reader click without a press; so does a mouse whose pointerdown the page swallowed.
  for (const more of [{detail:0, clientX:0, clientY:0}, {detail:1}]) {
    page.fire("click", button, more);
    assert.equal(page.sent.splice(0).length, 1, JSON.stringify(more));
  }
  page.wait(500);
  // Neither a script, a second finger nor another button of the mouse or pen.
  for (const more of [{isTrusted:false}, {isPrimary:false}, {button:2}]) {
    page.fire("pointerdown", button, more);
    assert.deepEqual([sent(), page.early.size], [[], 0], JSON.stringify(more));
  }
  // A held press that ran out of time has sent already; a key pressed meanwhile is a press of its own.
  page.fire("pointerdown", button);
  page.wait(5000);
  assert.equal(page.early.size, 0);
  page.fire("click", button);
  assert.deepEqual(sent(), [SENT]);
  page.fire("pointerdown", button);
  page.fire("click", button, {detail:0});
  page.fire("click", button);
  assert.equal(sent().length, 2);
});

test("the marks stay until the press ends, and its click reaches no page element", () => {
  const {page, outer, host} = dialogPage(), body = page.document.body;
  const drawn = () => page.hosts().length;
  page.send(SHOW);
  const down = () => page.fire("pointerdown", cancelOf(page)), gone = () => page.send({action:"clear", claim:"g-1"});
  down();
  gone();
  assert.equal(drawn(), 1, "the button goes while it is held");
  // Neither a look, a screenshot nor the agent's next point moves the button from under the finger.
  const banner = host().shadow.children[1];
  page.open(outer, true);
  page.look();
  page.send({action:"conceal", on:true});
  page.send({action:"point", claim:"g-1", x:410, y:18});
  assert.deepEqual([host().parent, host().style.props.display, banner.className], [page.document.documentElement, undefined, "banner"]);
  page.close(outer);
  page.fire("pointerup", cancelOf(page));
  assert.equal(drawn(), 1, "the button goes before its click");
  page.fire("click", cancelOf(page));
  assert.equal(drawn(), 1, "the button goes before a second press");
  page.wait(500);
  assert.deepEqual([drawn(), page.early.size, page.ctx.trustyOverlay], [0, 0, null]);
  // The page closed the dialog under the button: Chrome gives the click to a parent, and the page must not get it.
  page.send(SHOW);
  down();
  gone();
  const lost = page.fire("click", body);
  assert.deepEqual([lost.page, lost.prevented, drawn(), page.early.size], [false, true, 0, 0]);
  assert.equal(page.fire("click", body).page, true, "a later click of the user is kept from the page");
  // A script's click and a key's are not of this press; a press elsewhere ends this one, and its click arrives.
  page.send(SHOW);
  down();
  for (const more of [{isTrusted:false}, {detail:0}]) assert.equal(page.fire("click", body, more).page, true);
  gone();
  page.fire("pointerdown", body, {pointerId:1});
  assert.deepEqual([drawn(), page.fire("click", body).page], [0, true]);
  // An op under another claim during the press keeps the marks, and the old clear does not end them.
  page.send(SHOW);
  down();
  gone();
  const same = host();
  page.send({...SHOW, claim:"g-2"});
  page.fire("click", cancelOf(page));
  page.wait(500);
  assert.deepEqual([host(), drawn()], [same, 1]);
  page.send({action:"clear", claim:"g-2"});
  assert.equal(drawn(), 0);
});

test("the marks go in bounded time when the end of a press never arrives", () => {
  const ends = {
    "nothing at all":[page => { page.wait(4999); }, 1, page => page.wait(5000)],
    "a pointercancel":[page => page.fire("pointercancel", page.document.body, {pointerId:2}), 1, page => page.fire("pointercancel", page.document.body)],
    "the window's blur":[page => page.fire("blur", page.document.body), 1, page => page.fire("blur", page.window)],
    "a pointerup without a click":[page => page.fire("pointerup", page.document.body), 1, page => page.wait(500)]};
  for (const [what, [before, left, last]] of Object.entries(ends)) {
    const page = contentPage();
    page.send(SHOW);
    page.fire("pointerdown", cancelOf(page));
    page.send({action:"clear", claim:"g-1"});
    before(page);
    assert.equal(page.hosts().length, left, what);
    last(page);
    assert.deepEqual([page.hosts().length, page.early.size, page.looks.size], [0, 0, 0], what);
  }
  // The marks' own time runs out during a press: they go when it ends.
  const page = contentPage();
  page.send(SHOW);
  page.fire("pointerdown", cancelOf(page));
  [...page.timers.values()].find(timer => timer.ms === SHOW.ttl_ms).fn();
  assert.equal(page.hosts().length, 1);
  page.fire("click", cancelOf(page));
  page.wait(500);
  assert.equal(page.hosts().length, 0);
});

test("the second press of a double-click stays on the button and reaches no page element", () => {
  const {page} = dialogPage(), body = page.document.body, drawn = () => page.hosts().length;
  const sent = () => page.sent.splice(0).length, gone = () => page.send({action:"clear", claim:"g-1"});
  const click = (more = {}) => ["pointerdown", "mousedown", "pointerup", "mouseup", "click"].map(type => page.fire(type, cancelOf(page), more).page);
  page.send(SHOW);
  click();
  gone(); // Also when it arrives only after the click.
  assert.deepEqual([sent(), drawn()], [1, 1]);
  assert.deepEqual([...click({detail:2}), page.fire("dblclick", cancelOf(page), {detail:2}).page].includes(true), false);
  assert.deepEqual([sent(), drawn()], [0, 1], "the second press is a second Cancel, or finds no button");
  page.wait(499);
  assert.equal(drawn(), 1);
  page.wait(500);
  assert.deepEqual([drawn(), page.early.size, page.looks.size], [0, 0, 0]);
  // A press elsewhere is the page's, at once, and so is a key or a script meanwhile.
  page.send(SHOW);
  click();
  gone();
  for (const more of [{isTrusted:false}, {detail:0}]) assert.equal(page.fire("click", body, more).page, true);
  assert.equal(page.fire("pointerdown", body).page, true);
  assert.deepEqual([drawn(), page.fire("click", body).page, sent()], [0, true, 1]);
  // No `clear`: the first press was taken for the agent's own, so the second one must count.
  page.send(SHOW);
  click();
  click();
  assert.equal(sent(), 2);
  page.wait(500);
  assert.equal(drawn(), 1);
  // New work in the tab makes the button live at once.
  click();
  gone();
  sent();
  page.send({...SHOW, claim:"g-2"});
  assert.deepEqual([page.early.size, drawn()], [0, 1]);
  click();
  assert.equal(sent(), 1);
});

test("a double-click in a dialog of the page's own shadow root stays on the button too", () => {
  const {page} = dialogPage(), widget = page.node("x-widget"), dialog = page.node("dialog");
  page.document.body.append(widget);
  widget.attachShadow({mode:"closed"}).append(dialog);
  page.open(dialog, true);
  page.send(SHOW);
  const button = cancelOf(page), host = page.ctx.trustyOverlay.host;
  assert.equal(host.parent, dialog);
  // At the window the target is the element around the page's root, not the marks' host.
  const click = () => ["pointerdown", "pointerup", "click"].forEach(type => page.fire(type, button, {at:widget}));
  click();
  page.send({action:"clear", claim:"g-1"});
  click();
  assert.deepEqual([page.sent.length, host.isConnected], [1, true]);
  page.wait(500);
  assert.equal(host.isConnected, false);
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

// #12983: where a real press goes. Both dialogs of the page are children of its body.
const dialogPage = () => {
  const page = contentPage(), [outer, other] = ["dialog", "dialog"].map(page.node), inner = page.node("dialog");
  outer.append(inner);
  page.document.body.append(outer, other);
  const host = () => page.ctx.trustyOverlay.host;
  return {page, outer, inner, other, host, reached:() => host().getRootNode().elementFromPoint() === host()};
};

test("the marks go into the open dialog where the button can be pressed and come back", () => {
  const {page, outer, inner, other, host, reached} = dialogPage();
  page.send(SHOW);
  assert.deepEqual([host().parent, reached()], [page.document.documentElement, true]);
  // Opened after the banner: a popover above the dialog is as inert as the rest of the page.
  page.open(outer, true);
  assert.equal(reached(), false);
  page.look();
  assert.deepEqual([host().parent, reached()], [outer, true]);
  // A dialog in the dialog, then one that stands earlier in the document but opened later.
  page.open(inner, true);
  page.look();
  assert.deepEqual([host().parent, reached()], [inner, true]);
  page.close(inner);
  page.look();
  assert.deepEqual([host().parent, reached()], [outer, true]);
  page.close(outer);
  page.open(other, true);
  page.open(outer, true);
  page.look();
  assert.deepEqual([host().parent, reached()], [outer, true]);
  // Closed: the marks in it are not drawn. Removed: they go with it. Both times they come back in the page.
  page.close(outer);
  page.look();
  assert.deepEqual([host().parent, reached()], [other, true]);
  other.remove();
  assert.equal(host().isConnected, false);
  page.look();
  assert.deepEqual([host().parent, reached()], [page.document.documentElement, true]);
  assert.equal(page.look(3), undefined);
  assert.equal(page.layer.filter(n => n === host()).length, 1);
});

test("the marks are drawn into a dialog that was open before, also one in a closed shadow root", () => {
  for (const show of [p => p.send(SHOW), p => { p.send(SHOW); p.send(SHOW); }]) {
    const {page, host, reached} = dialogPage(), widget = page.node("x-widget"), dialog = page.node("dialog");
    page.document.body.append(widget);
    widget.attachShadow({mode:"closed"}).append(dialog);
    page.open(dialog, true);
    show(page);
    assert.deepEqual([host().parent, reached()], [dialog, true], "not at the show itself");
  }
});

test("the marks go above what the page opened later, and come back after the page removed them", () => {
  const {page, host, reached} = dialogPage();
  page.send(SHOW);
  // A popover of the page over the button.
  const video = page.node("video");
  page.document.body.append(video);
  page.open(video, false);
  assert.equal(page.hit(), video);
  page.look();
  assert.deepEqual([page.hit(), reached()], [host(), true]);
  for (let i = 0; i < 20; i++) {
    host().remove();
    page.look();
    assert.equal(reached(), true, String(i));
  }
  // Hidden for a screenshot: a look moves and shows nothing. Afterwards it does.
  page.send({action:"conceal", on:true});
  page.open(video, false);
  page.look();
  assert.equal(page.hit(), video);
  page.send({action:"conceal", on:false});
  page.look();
  assert.equal(reached(), true);
  page.send({action:"clear", claim:"g-1"});
  assert.deepEqual([page.hosts().length, page.looks.size, page.ctx.trustyOverlay], [0, 0, null]);
});

test("the marks go into the full-screen element, or its shadow root, and wait while a video is full screen", () => {
  for (const [tag, shadow] of [["div", false], ["x-player", true], ["video", false]]) {
    const {page, host, reached} = dialogPage(), full = page.node(tag), root = page.document.documentElement;
    page.document.body.append(full);
    const inner = shadow ? full.attachShadow({mode:"closed"}) : null;
    page.send(SHOW);
    page.open(full, true);
    assert.equal(reached(), false, "Chrome makes all outside the full-screen element inert");
    page.look();
    assert.deepEqual([host().parent === (tag === "video" ? root : inner ?? full), reached()], [true, tag !== "video"], tag);
    // The page leaves full screen, then takes the element away.
    page.close(full);
    page.look(2);
    assert.equal(reached(), true, tag + " after full screen");
    full.remove();
    page.look();
    assert.deepEqual([host().parent === root, reached()], [true, true], tag + " removed");
  }
});

test("a page where no place works is tried less and less often", () => {
  const {page, host} = dialogPage(), append = page.document.documentElement.append;
  page.send(SHOW);
  let tries = 0;
  page.document.documentElement.append = function (...kids) { tries++; append.apply(this, kids); };
  // A dialog the marks cannot be put into, as when the page makes it inert itself.
  const wall = page.node("div");
  page.document.body.append(wall);
  page.open(wall, true);
  wall.matches = () => false;
  page.look(100);
  assert.ok(tries >= 8 && tries <= 12, `${tries} tries in 100 looks`);
  assert.equal(host().parent, page.document.documentElement);
  page.close(wall);
  page.look(16);
  assert.equal(page.hit(), host());
});

test("the page checks look past the marks: the same answers with and without the overlay", async () => {
  const readSource = await readFile(new URL("../../extension/pages_read.js", import.meta.url), "utf8");
  const [covered] = readSource.match(/function covered\(el\) \{[\s\S]*?\n    \}/);
  const answers = [];
  for (const [shown, slotted] of [[false], [true], [true, true]]) {
    const page = underOverlay(shown, slotted), f = await codeFixture(), {grant} = await connectGrant(f);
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
  assert.deepEqual(answers[2], answers[0], "slotted under the marks in a shadow root");
});

test("the ref's click point is found under the marks", async () => {
  const source = await readFile(new URL("../../extension/pages.js", import.meta.url), "utf8");
  const [loop] = source.match(/const atPoint = [\s\S]*?return \{error:"Obscured"\};/);
  const at = (shown, slotted) => {
    const page = underOverlay(shown, slotted);
    return vm.runInNewContext(`((el) => { ${loop} return "hit"; } })(el)`,
      {...page.world, el:page.el});
  };
  assert.deepEqual([at(false), at(true), at(true, true)], ["hit", "hit", "hit"]);
});

test("a hit test past the marks also sees what is slotted under the button", () => {
  const {page, host} = dialogPage(), {document} = page, widget = page.node("x-widget"), dialog = page.node("dialog");
  document.body.append(widget);
  const root = widget.attachShadow({mode:"closed"}), slotted = page.node("button"), asked = [];
  root.append(dialog);
  page.open(dialog, true);
  page.send(SHOW);
  assert.equal(host().parent, dialog);
  const {style} = cancelOf(page), at = root => page.ctx.trustyOverlay.at(root, 410, 18);
  let real = null; // What the page itself has above the slotted element.
  document.elementFromPoint = () => { asked.push(style.pointerEvents); return real ?? (style.pointerEvents === "none" ? slotted : widget); };
  root.elementFromPoint = () => style.pointerEvents === "none" ? dialog : host();
  assert.deepEqual([at(document) === slotted, at(root) === dialog, style.pointerEvents], [true, true, "auto"]);
  // An element of the page that covers it is still what a hit test meets; the button stays pressable for that.
  asked.length = 0;
  real = page.node("div");
  assert.equal(at(document), real);
  assert.deepEqual(asked, ["auto"]);
  // The widget's own content over the slotted element covers it for real.
  real = widget;
  assert.equal(at(document), widget);
  assert.equal(at(null), undefined);
  assert.equal(style.pointerEvents, "auto");
});

test("the agent's own trusted click on the button cancels nothing and is not reported as done", async () => {
  // The banner did not move away, so the agent's click also presses Cancel. The message leaves at its pointerdown, or
  //   at the click when the page swallowed that.
  for (const type of ["mousePressed", "mouseReleased"]) {
    const f = await codeFixture(), {grant} = await connectGrant(f), cmd = f.chrome.debugger.sendCommand;
    const cancel = at => f.chrome.runtime.onMessage.fire({type:"trusty-cancel", ...at},
      {id:"jabfhcolknbbdajilgpficniedhcfahc", frameId:0, tab:{id:7}}, () => {});
    f.chrome.debugger.sendCommand = async (d, method, params) => {
      if (params?.type === type) cancel({x:params.x, y:params.y});
      return cmd(d, method, params);
    };
    const r = await f.command("page_click", {grant, tab:7, document:"doc-7", ref:"1.0"});
    assert.equal(r.error, "Obscured", type + " " + JSON.stringify(r));
    assert.equal(f.ctx.TrustyCancel.blocked(7), false, type);
    // The user's press elsewhere on the button, or there after a while, does cancel.
    await cancel({x:60, y:20});
    assert.equal(f.ctx.TrustyCancel.blocked(7), true, type);
  }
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
