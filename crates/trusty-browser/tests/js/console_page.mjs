// A tab with a console for the read of page_console_read (#11213): the shipped worker over the fake Chrome of
// fixture.mjs, with a debugger that fails on any command outside control 17's list, replays stored events before it
// answers Runtime.enable as Chrome does, and can fall silent. Time is virtual and moves only in `pass`.
import assert from "node:assert/strict";
import {codeFixture, connectGrant, plain, seedRow, settle} from "./fixture.mjs";

export const ID = "jabfhcolknbbdajilgpficniedhcfahc", CANARY = "CANARY-11213";
export const READ = {document:"doc-7", window_ms:1000, max_entries:100, reload:false};
export const EMULATE = {javascript:false, color_scheme:"dark", width:0, height:0};
// Control 17, and the bypass emulation.js renews for active header rules. Runtime.discardConsoleEntries is not here.
const ALLOWED = ["Runtime.enable", "Runtime.disable", "Network.enable", "Network.disable", "Page.enable", "Page.disable",
  "Target.setAutoAttach", "Target.detachFromTarget", "Network.setBypassServiceWorker"];
// What reload_gate.js may send besides, and only for a read with `reload` (control 17 as amended).
export const RELOAD = ["Page.getFrameTree", "Network.setBypassServiceWorker", "Fetch.enable", "Page.reload", "Fetch.continueRequest",
  "Fetch.failRequest", "Fetch.disable", "Page.stopLoading", "Page.handleJavaScriptDialog"];
const OUTSIDE = /^Emulation\./; // page_emulate's own, before and after a read.

// Script contexts of tab 7: 1 is the page's own; `frame` and `world` make others.
export const main = {id:1, origin:"https://a.test", auxData:{isDefault:true, type:"default", frameId:"F1"}};
export const frame = (id, origin, frameId = `F${id}`) => ({id, origin, auxData:{isDefault:true, type:"default", frameId}});
export const context = c => ["Runtime.executionContextCreated", {context:c}];
export const text = value => ({type:"string", value});
export const log = (args, more = {}) => ["Runtime.consoleAPICalled", {type:"log", executionContextId:1,
  args:[args].flat().map(a => typeof a === "string" ? text(a) : a), timestamp:Date.now() + 1e9,
  stackTrace:{callFrames:[{functionName:"f", scriptId:"1", url:"https://a.test/app.js", lineNumber:4, columnNumber:8}]}, ...more}];
export const thrown = (description, more = {}) => ["Runtime.exceptionThrown", {timestamp:Date.now() + 1e9,
  exceptionDetails:{text:"Uncaught", lineNumber:1, columnNumber:2, url:"https://a.test/app.js", executionContextId:1,
    exception:{type:"object", subtype:"error", className:"Error", description}, ...more}}];
export const request = (id, url, more = {}) => ["Network.requestWillBeSent", {requestId:id, frameId:"F1", type:"Fetch", loaderId:`L-${more.frameId ?? "F1"}`,
  ...more, request:{url, method:"GET", headers:{}, ...more.request}}];
// A child frame now shows the document that `loaderId` loaded.
export const moved = (frameId, loaderId) => ["Page.frameNavigated", {frame:{id:frameId, parentId:"F1", loaderId, url:"https://b.test/"}}];
export const response = (id, status, more = {}) => ["Network.responseReceived", {requestId:id, response:{status, ...more}}];
export const failure = (id, errorText, more = {}) => ["Network.loadingFailed", {requestId:id, errorText, ...more}];

export async function open({version = 148, ...options} = {}) {
  const f = await codeFixture(options), {grant} = await connectGrant(f), other = seedRow(f, "g-other");
  f.ctx.navigator = {userAgent:`Mozilla/5.0 Chrome/${version}.0.0.0 Safari/537.36`};
  const base = Date.now();
  f.ctx.Date = class extends Date { static now() { return base + f.clock.now; } };
  f.clock.manual = true;
  // `replay` and `children[sid]` are the events Chrome sends before it answers Runtime.enable; `silent` names the
  //   command from which on nothing is answered; `on` is what is enabled, by session; `foul` what must stay empty.
  const page = {held:new Set(), log:[], attaches:0, on:new Set(), replay:[context(main)], children:{}, silent:null, mute:false,
    foul:[], busy:null,
    // How Chrome answers Page.reload; null: a read may not send it. `method` made the page, `status` is the server's answer,
    //   `quiet`: Chrome shows nothing, `dialog`: the page asks first, `stuck`: the server never answers, `before`, `pending`
    //   and `load` are the events before the reload starts, while its request is held and after its document shows.
    //   `served` is what reached the server. As in Chrome, Fetch.disable and a detach let a held request go.
    reload:null, served:[], fetch:false, bypass:false, waiting:null, dialog:false, now:() => base + f.clock.now, get attached() { return this.held.has(7); }};
  const detaches = new Set();
  const fire = (events, sessionId) => {
    for (const [method, params] of events) f.chrome.debugger.onEvent.fire(sessionId ? {tabId:7, sessionId} : {tabId:7}, method, params);
  };
  const serve = () => {
    const {method = "GET", status = 200, loader = "R1", doc = "doc-new", origin = "https://a.test", stuck, load = [], committed} = page.reload ?? {};
    if (!page.waiting) return;
    page.waiting = null;
    page.served.push(method);
    if (stuck) return;
    fire([response(loader, status)]);
    Object.assign(f.tabs.get(7), {doc, origin});
    fire(committed ?? [["Runtime.executionContextsCleared", {}],
      ["Page.frameNavigated", {frame:{id:"F1", loaderId:loader, url:`${origin}/`}}], context({...main, origin, id:21})]);
    fire(load);
  };
  const reloading = () => {
    const {method = "GET", loader = "R1", quiet, dialog, before = [], pending = []} = page.reload;
    fire(before);
    if (quiet) return;
    if (dialog) { page.dialog = true; fire([["Page.javascriptDialogOpening", {type:"beforeunload", message:CANARY, url:"https://a.test/"}]]); return; }
    fire([["Page.frameStartedNavigating", {frameId:"F1", loaderId:loader, navigationType:"reload", url:"https://a.test/"}]]);
    page.waiting = loader;
    fire([request(loader, "https://a.test/", {type:"Document", loaderId:loader, request:{method}})]);
    if (page.fetch) fire([["Fetch.requestPaused", {requestId:"p", networkId:loader, frameId:"F1", request:{url:"https://a.test/", method}}]]);
    else serve();
    fire(pending);
  };
  const gone = () => { page.fetch = page.bypass = false; serve(); };
  Object.assign(f.chrome.debugger, {
    onDetach:{addListener:fn => detaches.add(fn), removeListener:fn => detaches.delete(fn),
      fire:reason => { page.held.delete(7); page.on.clear(); for (const fn of [...detaches]) fn({tabId:7}, reason); }},
    getTargets:async () => [...page.held].map(tabId => ({tabId, attached:true})),
    attach:async ({tabId}) => {
      if (page.busy) throw new Error(page.busy);
      if (page.held.has(tabId)) throw new Error("Another debugger is already attached to the tab with id: 7.");
      page.attaches += 1;
      page.held.add(tabId);
    },
    detach:async ({tabId}) => {
      if (!page.held.delete(tabId)) throw new Error("Debugger is not attached to the tab with id: 7.");
      if (tabId === 7) { page.on.clear(); gone(); }
    },
    sendCommand:async ({tabId, sessionId}, method, params) => {
      if (!page.held.has(tabId)) throw new Error("Debugger is not attached to the tab with id: 7.");
      if (!ALLOWED.includes(method) && !OUTSIDE.test(method) && !(page.reload && RELOAD.includes(method))) page.foul.push(method);
      page.log.push(sessionId ? `${sessionId} ${method}` : method);
      const [domain, verb] = method.split("."), key = `${sessionId ?? "tab"} ${domain}`;
      if (verb === "enable") page.on.add(key);
      if (verb === "disable") page.on.delete(key);
      if (method === "Target.detachFromTarget") for (const k of [...page.on]) if (k.startsWith(`${params.sessionId} `)) page.on.delete(k);
      page.mute ||= method === page.silent;
      // Carried out also when Chrome answers nothing.
      if (method === "Fetch.enable") page.fetch = true;
      if (method === "Fetch.disable") { page.fetch = false; serve(); }
      if (method === "Network.setBypassServiceWorker") page.bypass = params.bypass;
      if (method === "Network.disable" && !sessionId) page.bypass = false;
      if (method === "Fetch.failRequest" || method === "Page.stopLoading") page.waiting = null;
      if (method === "Page.handleJavaScriptDialog") page.dialog = false;
      if (method === "Fetch.continueRequest") serve();
      if (page.mute) return new Promise(() => {});
      if (method === "Runtime.enable") fire(sessionId ? page.children[sessionId] ?? [] : page.replay, sessionId);
      if (page.fails === method) throw new Error(`Cannot access "https://a.test/${CANARY}"`);
      if (method === "Page.reload") f.ctx.setTimeout(reloading, 0);
      return method === "Page.getFrameTree" ? {frameTree:{frame:{id:"F1"}}} : {};
    },
  });
  // As Chrome with the manifest's hosts: https and loopback http only.
  f.chrome.permissions.contains = async ({origins}) => origins.every(o => /^https:|^http:\/\/(?:127\.0\.0\.1|localhost)\//.test(o));
  // Fires the timers of the next `ms`, or until `done()`.
  const pass = async (ms, done = () => false) => {
    const end = f.clock.now + ms;
    for (await settle(); !done(); await settle()) {
      const next = [...f.timers].reduce((a, b) => !a || b[1].at < a[1].at ? b : a, null);
      if (!next || next[1].at > end) { f.clock.now = end; return; }
      f.timers.delete(next[0]);
      f.clock.now = Math.max(f.clock.now, next[1].at);
      next[1].fn();
    }
  };
  // Starts a read; `reply` is null until it has answered.
  let serial = 0;
  const start = async (fields = {}) => {
    const id = `r${++serial}`;
    void f.native.onMessage.fire({id, op:"page_console_read", email:"qa@example.org", grant, tab:7, ...READ, ...fields});
    await settle();
    return {get reply() {
      const {id:_, ...reply} = plain(f.sent.findLast(m => m.id === id) ?? {});
      return "ok" in reply ? reply : null;
    }};
  };
  // A whole read during which Chrome sends `events` of the tab.
  const read = async (events = [], fields = {}) => {
    const one = await start(fields);
    fire(events);
    await pass(40000, () => one.reply);
    assert.deepEqual(page.foul, [], "a command outside control 17's list");
    return one.reply;
  };
  const clean = why => {
    assert.equal(page.attached, false, `${why}: the debugger stayed attached`);
    assert.deepEqual([...page.on], [], `${why}: left on`);
    assert.deepEqual([page.fetch, page.bypass, page.dialog, page.waiting], [false, false, false, null], `${why}: of the reload`);
    assert.deepEqual(page.foul, [], why);
  };
  return {f, grant, other, page, fire, pass, start, read, clean, plain};
}
