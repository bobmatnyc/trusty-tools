// The extension harness for the crate's own extension tree (#11211): the fake
// Chrome, native hosts and broker of python/trusty-browser/tests/test_worker.mjs,
// loading crates/trusty-browser/extension instead. Keep the two in step.
import assert from "node:assert/strict";
import {createHmac, webcrypto} from "node:crypto";
import {readFile} from "node:fs/promises";
import vm from "node:vm";

const source = await readFile(new URL("../../extension/worker.js",import.meta.url),"utf8");
const pagesSource = await readFile(new URL("../../extension/pages.js",import.meta.url),"utf8");
const codesSource = await readFile(new URL("../../extension/codes.js",import.meta.url),"utf8");
const readSource = await readFile(new URL("../../extension/pages_read.js",import.meta.url),"utf8");
const emulationSource = await readFile(new URL("../../extension/emulation.js",import.meta.url),"utf8");
const framesSource = await readFile(new URL("../../extension/pages_frames.js",import.meta.url),"utf8");
// #12983: the real indicator, so the tab group and the marks it draws are exercised.
const indicatorSource = await readFile(new URL("../../extension/indicator.js",import.meta.url),"utf8");
// #13486: the rendering timing observer pages.js loads.
const timingSource = await readFile(new URL("../../extension/timing.js",import.meta.url),"utf8");
// #14546, #11213: the checked reload pages.js loads before the capture and the console read.
const gateSource = await readFile(new URL("../../extension/reload_gate.js",import.meta.url),"utf8");
// #13580: the network capture pages.js loads.
const netcapSource = await readFile(new URL("../../extension/netcapture.js",import.meta.url),"utf8");
// #13580: the secret shapes netcapture.js masks in text.
const secretTextSource = await readFile(new URL("../../extension/secret_text.js",import.meta.url),"utf8");
// #11213: the console read and its text rules pages.js loads.
const consoleTextSource = await readFile(new URL("../../extension/console_text.js",import.meta.url),"utf8");
const consoleReadSource = await readFile(new URL("../../extension/console_read.js",import.meta.url),"utf8");
// #14102: the extra request headers and the capture masks pages.js loads.
const masksSource = await readFile(new URL("../../extension/header_masks.js",import.meta.url),"utf8");
const headersSource = await readFile(new URL("../../extension/headers.js",import.meta.url),"utf8");
// #14053: the range replacement pages.js loads.
const textSource = await readFile(new URL("../../extension/pages_text.js",import.meta.url),"utf8");
// #12983: the user's Cancel pages.js loads.
const cancelSource = await readFile(new URL("../../extension/cancel.js",import.meta.url),"utf8");
// #14813: the checks of a lease on an attached page, which pages.js loads.
const pinSource = await readFile(new URL("../../extension/pages_pin.js",import.meta.url),"utf8");
// #14814: the full DOM of an attached page, which pages.js loads.
const domSource = await readFile(new URL("../../extension/pages_dom.js",import.meta.url),"utf8");
// #14813: the page the panel attaches to a message.
const panelPageSource = await readFile(new URL("../../extension/panel_page.js",import.meta.url),"utf8");
// #13300: the Architect side panel's link to the broker.
const panelSource = await readFile(new URL("../../extension/panel_link.js",import.meta.url),"utf8");
// #12437: getManifest answers the real manifest, so the worker keeps exactly the host patterns it declares.
const manifest = JSON.parse(await readFile(new URL("../../extension/manifest.json",import.meta.url),"utf8"));
// importScripts by file name: pages.js loads pages_read.js, emulation.js (#11371) and pages_frames.js (#11808)
// itself (#11355); #12983: indicator.js is the real one.
const scripts = {"pages.js":pagesSource, "pages_read.js":readSource, "emulation.js":emulationSource,
  "pages_frames.js":framesSource, "codes.js":codesSource, "indicator.js":indicatorSource,
  "panel_link.js":panelSource, "timing.js":timingSource, "netcapture.js":netcapSource, "secret_text.js":secretTextSource,
  "cancel.js":cancelSource, "header_masks.js":masksSource, "headers.js":headersSource, "pages_text.js":textSource,
  "console_text.js":consoleTextSource, "console_read.js":consoleReadSource, "reload_gate.js":gateSource,
  "pages_pin.js":pinSource, "panel_page.js":panelPageSource, "pages_dom.js":domSource};
const loader = (ctx, patch) => (...files) => { for (const file of files) vm.runInContext(patch(file, scripts[file]), ctx); };
const id = "jabfhcolknbbdajilgpficniedhcfahc";
// #11356: every page_read frame carries its read controls.
const READ = {scope_ref:null, max_chars:50000, viewport_only:false, include_text:false};
const profile = "example", email = "qa@example.org", secret = "a".repeat(64);
const route = "http://127.0.0.1:1234/app";

function event() {
  let cb;
  return {addListener(fn){cb = fn;}, fire(...args){return cb(...args);}};
}


function sign(role,h,serverNonce,key=secret) {
  const data = JSON.stringify(["trusty-browser-native-v1",role,"chrome-extension://"+id,
    h.profile,h.email,h.incarnation,h.nonce,serverNonce]);
  return createHmac("sha256",key).update(data).digest("hex");
}


const settle = async () => { for (let i = 0; i < 30; i++) await new Promise(r => setImmediate(r)); };
const plain = value => JSON.parse(JSON.stringify(value));
const ENROLLED = {enrollment:{profile, key:secret, email, workflow:"w", url:route, account:"a"}};
const PAIRED = {pairing:{profile:"5f0c6b1e-2d4a-4c8e-9b7a-1e2f3a4b5c6d", email, key:"b".repeat(64)}};

// A browser with explicit tabs, a fake broker behind both native hosts, and the real worker table.
// `patch(file, text)` edits a source, to show what a test does without a guard, or a switch's other setting (#12983).
// #12437: `origins` are per-site host permissions an earlier build acquired, `refuse` the ones whose removal
//   Chrome rejects, `scripts` the registered content script ids; `logs` collects console.error calls.
async function codeFixture({session:seed = {}, held = false, tabs:layout, live = [], local:localSeed = ENROLLED,
  ack, stamp:manifestStamp = null, incarnation:life = "epoch-1", origins:granted = [], refuse = [], scripts:registered = [],
  patch = (_, text) => text} = {}) {
  const logs = [], sent = [], ran = [], queries = [], updates = [], brokerCalls = [], alarms = [], badge = [], cdp = [], switches = [], focused = [];
  // #12983: tab groups by id ({id, windowId, title, color}); a tab's `group` is its groupId (-1 when none).
  const groups = new Map(); let groupSerial = 100;
  // #12983: indicator_content.js injections and the messages the content script answered.
  const injected = [], marks = [];
  // #14448: `clock.now` is the fake time in ms. A 25 ms timer (a read of the settling page size) fires by itself,
  //   unless a test sets `clock.manual` and fires every timer at its `at`.
  const VIEW_STEP = 25, clock = {now:0, manual:false};
  const timers = new Map(); let serial = 0, mintSerial = 0, generation = 0, reloads = 0;
  const tabs = new Map(Object.entries(layout || {
    7:{origin:"https://a.test", title:"Alpha", active:true},
    8:{origin:"https://b.test", title:"Beta", active:false},
    9:{origin:"https://c.test", title:"Gamma", active:false},
  }).map(([id, t]) => [Number(id), {doc:"doc-" + id, ...t}]));
  const perms = {held, removed:0, requested:0, origins:[...granted]};
  const sessionStore = {...(life === null ? {} : {incarnation:life}), ...structuredClone(seed)};
  const localStore = structuredClone(localSeed);
  const failures = {sessionSet:false};
  const listeners = new Set();
  const ok = {grants:[...live]};
  const fakeBroker = msg => {
    if (msg.op === "connect") {
      const live = ok.grants.find(g => g.state === "active" && g.scope === "profile");
      if (live) return {ok:true, grant:live.grant, scope:"profile", profile:msg.profile};
      const grant = "g-" + String(++mintSerial).padStart(12, "0");
      ok.grants.push({grant, scope:"profile", state:"active", agents:0, idle_s:0});
      return {ok:true, grant, scope:"profile", profile:msg.profile};
    }
    if (msg.op === "grants") return {ok:true, grants:ok.grants};
    if (msg.op === "revoke_grant") {
      const before = ok.grants.length;
      ok.grants = ok.grants.filter(g => g.grant !== msg.grant);
      return before === ok.grants.length ? {ok:false, error:"UnknownGrant"} : {ok:true, revoked:1};
    }
    if (msg.op === "revoke_grants") { const revoked = ok.grants.length; ok.grants = []; return {ok:true, revoked}; }
    if (msg.op === "pair" || msg.op === "unpair") return {ok:true, profile:msg.profile};
    return {ok:false, error:"InvalidRequest"};
  };
  let broker = fakeBroker;
  let moves = 0;
  const go = (tab, t, next) => {
    const doc = "doc-" + tab + "-" + ++moves;
    // #11354: a slow navigation keeps the old document current until `land` commits it.
    const commit = () => { if (next !== t.origin) t.activeTab = false; t.origin = next; t.doc = doc; t.status = "complete"; };
    if (t.slow) {
      t.status = "loading";
      setImmediate(() => { for (const l of [...listeners]) l(tab, {status:"loading"}); });
      t.land = () => { commit(); for (const l of [...listeners]) l(tab, {status:"complete"}); };
    } else {
      commit();
      setImmediate(() => { for (const l of [...listeners]) l(tab, {status:"loading"}); for (const l of [...listeners]) l(tab, {status:"complete"}); });
    }
    return {id:tab};
  };
  // #12639: a loopback http tab is reachable once its `http://<host>/*` pattern is held (any port).
  const loopback = t => { const u = new URL(t.origin); return u.protocol === "http:" && perms.origins.includes("http://" + u.hostname + "/*"); };
  const accessible = t => t && (t.activeTab || (perms.held && t.origin.startsWith("https:")) || loopback(t));
  const native = {onMessage:event(), onDisconnect:event(), postMessage(m){sent.push(m);}, disconnect(){this.closed = true;}};
  const chrome = {
    runtime:{id, onConnect:event(), onMessage:event(), onStartup:event(), onInstalled:event(),
      getManifest:() => ({...structuredClone(manifest), version_name:"0.2.0+" + (manifestStamp ?? "")}),
      // Chrome clears storage.session on chrome.runtime.reload().
      reload(){ reloads++; for (const k of Object.keys(sessionStore)) delete sessionStore[k]; },
      connectNative(name) {
        if (name === "com.trusty.browser") { native.closed = false; return native; }
        const port = {onMessage:event(), onDisconnect:event(), disconnect(){},
          postMessage(msg) {
            brokerCalls.push(structuredClone(msg));
            queueMicrotask(() => {
              const reply = broker(msg);
              if (reply === "disconnect") port.onDisconnect.fire(); else port.onMessage.fire(reply);
            });
          }};
        return port;
      }},
    storage:{
      local:{setAccessLevel:async()=>{},
        get:async keys => Object.fromEntries([keys].flat().map(k => [k, structuredClone(localStore[k])])),
        set:async data => { Object.assign(localStore, structuredClone(data)); },
        remove:async keys => { for (const k of [keys].flat()) delete localStore[k]; }},
      session:{
        get:async key => ({[key]:structuredClone(sessionStore[key])}),
        set:async data => { if (failures.sessionSet) throw new Error("quota"); Object.assign(sessionStore, structuredClone(data)); },
      }},
    identity:{getProfileUserInfo:async()=>({email}), onSignInChanged:event()},
    permissions:{
      request:async()=>{ perms.requested++; perms.held = true; return true; },
      // #14813: `perms.closed` are origins without a grant although every other one has it.
      contains:async query=>perms.held && !(perms.closed ?? []).some(o => query?.origins?.includes(o + "/*")),
      getAll:async()=>({permissions:[], origins:[...(perms.held ? ["https://*/*"] : []), ...perms.origins]}),
      remove:async({origins:drop = []} = {})=>{
        if (drop.some(o => refuse.includes(o))) throw new Error("You cannot remove required permissions.");
        let was = false;
        if (drop.includes("https://*/*")) { perms.removed++; was = perms.held; perms.held = false; }
        for (const o of drop) if (perms.origins.includes(o)) { perms.origins = perms.origins.filter(x => x !== o); was = true; }
        return was;
      },
    },
    alarms:{onAlarm:event(), create(name, info){ alarms.push({name, ...info}); }},
    // #12983: the real indicator draws the badge; `badge` records its text.
    action:{setBadgeBackgroundColor:async () => {}, setBadgeTextColor:async () => {}, setTitle:async () => {},
      setBadgeText:async ({text}) => { badge.push(text); }},
    tabGroups:{query:async ({windowId, title}) => [...groups.values()].filter(g =>
        g.windowId === windowId && (title === undefined || g.title === title)).map(g => ({...g})),
      update:async (id, props) => { const g = groups.get(id); if (!g) throw new Error("No group with id: " + id);
        Object.assign(g, props); return {...g}; }},
    windows:{update:async (win, props) => { focused.push({win, ...props}); return {id:win}; }},
    tabs:{
      get:async tab => { if (!tabs.has(tab)) throw new Error("No tab with id: " + tab); const t = tabs.get(tab);
        return {id:tab, status:t.status || "complete", windowId:t.window ?? 1, groupId:t.group ?? -1, pinned:t.pinned === true}; },
      // #12983: `t.windowType` other than "normal" refuses grouping, as Chrome does for popup and app windows.
      group:async ({tabIds, groupId, createProperties}) => {
        const moved = tabIds.map(id => tabs.get(id));
        if (moved.some(t => !t)) throw new Error("No tab");
        if (moved.some(t => (t.windowType ?? "normal") !== "normal")) throw new Error("Tabs can only be moved to and from normal windows.");
        if (groupId !== undefined && !groups.has(groupId)) throw new Error("No group with id: " + groupId);
        const id = groupId ?? ++groupSerial;
        if (groupId === undefined) groups.set(id, {id, windowId:createProperties?.windowId ?? 1, title:"", color:"grey"});
        for (const t of moved) t.group = id;
        return id;
      },
      query:async q => { queries.push(q); return [...tabs]
        .map(([tid, t], index) => ({id:tid, windowId:t.window ?? 1, index, active:t.active, status:t.status || "complete"}))
        // #14813: the panel asks for the active tab of one window.
        .filter(t => q?.windowId === undefined || (t.windowId === q.windowId && (q.active === undefined || t.active === q.active))); },
      update:async (tab, {url, active}) => {
        const t = tabs.get(tab);
        if (!t) throw new Error("No tab");
        if (active === true) {
          for (const other of tabs.values()) other.active = false;
          t.active = true;
          switches.push(tab);
          return {id:tab, windowId:1};
        }
        updates.push({tab, url});
        (t.past ||= []).push(t.origin); t.ahead = [];
        return go(tab, t, new URL(url).origin);
      },
      // #11292: history of origins per tab; Chrome rejects goBack/goForward with nothing to go to.
      goBack:async tab => { const t = tabs.get(tab); if (!t?.past?.length) throw new Error("Cannot find a next page in history.");
        (t.ahead ||= []).push(t.origin); return go(tab, t, t.past.pop()); },
      goForward:async tab => { const t = tabs.get(tab); if (!t?.ahead?.length) throw new Error("Cannot find a next page in history.");
        t.past.push(t.origin); return go(tab, t, t.ahead.pop()); },
      reload:async (tab, props) => { const t = tabs.get(tab); if (!t) throw new Error("No tab"); t.reloads = [...(t.reloads || []), props];
        return go(tab, t, t.origin); },
      onRemoved:event(), onUpdated:{addListener(l){listeners.add(l);}, removeListener(l){listeners.delete(l);}},
      // #12983: only the document the content script was injected into answers; `marks` records what it got.
      sendMessage:async (tab, message, {documentId} = {}) => {
        const t = tabs.get(tab);
        if (!t || t.content !== t.doc || documentId !== t.doc) throw new Error("Could not establish connection.");
        marks.push({tab, document:documentId, ...structuredClone(message)});
        return {shown:message.action !== "clear"};
      },
    },
    scripting:{getRegisteredContentScripts:async () => registered.map(id => ({id})),
      unregisterContentScripts:async ({ids}) => { for (const i of ids) registered.splice(registered.indexOf(i), 1); },
      executeScript:async ({target, func, args, files}) => {
      const t = tabs.get(target.tabId);
      if (!accessible(t)) throw new Error("Cannot access contents of the page");
      if (target.documentIds && !target.documentIds.includes(t.doc)) throw new Error("No document with id");
      // #12983: a file injection installs the content script in the tab's current document.
      if (files) { t.content = t.doc; injected.push({tab:target.tabId, files}); return [{frameId:0, documentId:t.doc}]; }
      if (func.name !== "pageProbe") ran.push({tab:target.tabId, func:func.name, args});
      // #12440: `t.visibility` is the document.visibilityState pageProbe reports (undefined when unset).
      // #14813: `t.url` is the address the pin checks compare; the in-page guard answers `t.guard`.
      const result = func.name === "pagePin" ? {ok:t.url === args[0]}
        : func.name === "pageGuard" ? {ok:true, ...(args[0] === null ? {passed:t.passed ?? 3, stopped:0} : {}), ...t.guard?.(args[0])}
        // #14813: `t.children` are the origins of the page's cross-origin frames, none of which answers.
        : func.name === "pageFrames" ? {origin:t.origin, url:t.url ?? t.origin + "/", root:true, children:t.children ?? [], place:"",
          frames:(t.children ?? []).map((origin, i) => ({place:String(i), boxed:true, shown:true, origin, unread:true}))}
        // #14960: `t.ready` is the document's readyState, which a loading frame leaves at "complete".
        : func.name === "pageCard" ? [t.url ?? t.origin + "/", t.origin, t.title, t.ready ?? t.status ?? "complete"]
        : func.name === "pageProbe" ? [t.origin, t.title, undefined, t.visibility]
        : func.name === "pageInspect" ? t.readResult ?? {origin:t.origin, url:t.origin + "/secret-path?q=1", title:t.title,
          text:"private page text", elements:[{ref:"1.0", tag:"button", role:"button", name:"Go"}], truncated:false}
        // #12246: `t.byFunc` answers one injected function by name (pageFocus after a coordinate click); a
        //   function there is called with (func, args) and may throw, as a failed injection rejects.
        : typeof t.byFunc?.[func.name] === "function" ? t.byFunc[func.name](func, plain(args))
        : t.byFunc?.[func.name] ?? (t.result || (func.name === "pageDrag" ? {ok:true, dropped:true} : {ok:true, x:10, y:20}));
      if (t.throwAfterRun && func.name !== "pageProbe") throw new Error("script error");
      // #12246: `t.docOf` answers one injected function from another document id.
      return [{frameId:0, documentId:t.docOf?.[func.name] ?? t.doc, result}];
    }},
    // #11294: CDP input. `t.dialog` opens one native dialog at the mouse press (`t.dialogFails` makes its
    // answer fail); `t.busy` refuses attach; `t.moveAt` names an event type after which the tab gets
    // `t.move` ({doc} or {origin}); `t.hang` names a method that answers only
    // when the test calls `t.release`. Like Chrome, attach needs
    // no host access.
    debugger:{onEvent:{fns:new Set(), addListener(fn){this.fns.add(fn);}, removeListener(fn){this.fns.delete(fn);},
        fire(...args){ for (const fn of [...this.fns]) fn(...args); }},
      attach:async ({tabId}) => {
        const t = tabs.get(tabId);
        if (t?.busy) throw new Error("Another debugger is already attached");
        cdp.push({tab:tabId, method:"attach"});
      },
      detach:async ({tabId}) => { cdp.push({tab:tabId, method:"detach"}); },
      sendCommand:async ({tabId}, method, params) => {
        cdp.push({tab:tabId, method, params});
        const t = tabs.get(tabId);
        // #14546: the top frame, which a capture asks for before it reloads.
        const answer = method === "Page.getFrameTree" ? {frameTree:{frame:{id:"F1"}}} : {};
        if (t.hang === method) return new Promise(done => { const before = t.release; t.release = () => { before?.(); done(answer); }; });
        if (t.dialogFails && method === "Page.handleJavaScriptDialog") throw new Error("No dialog is showing");
        if (t.dialog && method === "Input.dispatchMouseEvent" && params.type === "mousePressed")
          await chrome.debugger.onEvent.fire({tabId}, "Page.javascriptDialogOpening", t.dialog);
        if (t.moveAt && params?.type === t.moveAt) Object.assign(t, t.move);
        return answer;
      }},
  };
  const ctx = vm.createContext({chrome, crypto:webcrypto, TextEncoder, URL, console:{error:(...a) => logs.push(a.join(" "))},
    setTimeout:(fn, ms) => {
      const id = ++serial;
      timers.set(id, {fn, ms, at:clock.now + ms});
      if (ms === VIEW_STEP && !clock.manual) setImmediate(() => { if (timers.delete(id)) fn(); });
      return id;
    }, clearTimeout:t => timers.delete(t)});
  ctx.importScripts = loader(ctx, patch);
  vm.runInContext(patch("worker.js", source), ctx);
  await settle();
  // The broker's pairing acknowledgement; `liveIds` defaults to everything the fake broker lists.
  const handshake = async (liveIds, extra = {}) => {
    const hello = sent.findLast(m => m.type === "hello"), nonce = "d".repeat(64);
    const key = (localStore.enrollment || localStore.pairing).key;
    await native.onMessage.fire({type:"challenge", proof:sign("broker", hello, nonce, key), nonce});
    await native.onMessage.fire({ok:true, generation:"g" + ++generation, live:liveIds ?? ok.grants.map(g => g.grant), ...extra});
    await settle();
  };
  if (ack !== false && sent.length) await handshake(ack);
  let seq = 0;
  const command = async (op, fields = {}) => {
    const id = "c" + ++seq;
    // The broker always sends a dialog policy with a click (#11294).
    if (op === "page_click" && !("dialog" in fields)) fields = {...fields, dialog:"dismiss"};
    await native.onMessage.fire({id, op, email, ...fields});
    await settle();
    return plain(sent.findLast(m => m.id === id));
  };
  // #11239: a listener that does not claim the message never replies; Chrome then rejects
  // sendMessage, so the fixture rejects too instead of leaving the test pending forever.
  const popup = msg => new Promise((resolve, reject) => {
    if (chrome.runtime.onMessage.fire(msg, {id, url:"chrome-extension://" + id + "/setup.html"}, resolve) !== true) {
      reject(new Error("The message port closed before a response was received."));
    }
  }).then(async reply => {
    await settle();
    return plain(reply);
  });
  const table = () => plain(sessionStore.grants || {});
  return {ctx, chrome, native, logs, registered, sent, ran, cdp, queries, updates, switches, focused, brokerCalls, alarms, badge, timers, clock, tabs, perms, failures, groups, injected, marks,
    sessionStore, localStore, command, popup, table, handshake, live:ok, fakeBroker, reloads:() => reloads,
    setBroker(fn){ broker = fn; },
    // #14813: a tabs.onUpdated event.
    updated:(tab, info) => { for (const l of [...listeners]) l(tab, info); }, watchers:() => listeners.size,
    end:(grant, last, reason = "closed") => command("grant_end", {grant, reason, last}),
    // The broker's own end: it drops the grant from its list, then sends grant_end with `last`.
    brokerEnds(grant, reason = "revoked") {
      ok.grants = ok.grants.filter(g => g.grant !== grant);
      return command("grant_end", {grant, reason, last:ok.grants.length === 0});
    }};
}
// The popup requests https://*/* inside the Connect click, then sends `connect`.
const connectGrant = async f => {
  await f.chrome.permissions.request({origins:["https://*/*"]});
  return f.popup({type:"connect"});
};
// A grant row the broker also lists, for table and scope cases that need more than one row.
const seedRow = (f, grant, scope = "profile", tab = null) => {
  f.sessionStore.grants = {...(f.sessionStore.grants || {}), [grant]:{scope, tab}};
  f.live.grants.push({grant, scope, ...(tab === null ? {} : {tab}), state:"active", idle_s:0});
  return grant;
};

const cdpSteps = f => f.cdp.map(c => c.method + (c.params?.type ? ":" + c.params.type : ""));

export {ENROLLED, READ, cdpSteps, codeFixture, connectGrant, plain, seedRow, settle};
