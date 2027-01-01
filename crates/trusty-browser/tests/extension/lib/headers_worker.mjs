// The shipped worker on a fake Chrome for the extra request headers (#14102): a paired native port, session rules
// that can fail or stall, and a debugger whose service-worker bypass follows Chrome's own rules as the spike
// measured them. Time is virtual: it moves only in `pass`, `until` and `send`, so no bound depends on the host's
// load. Invented values.
import {createHmac, webcrypto} from "node:crypto";
import {readFile} from "node:fs/promises";
import vm from "node:vm";

const dir = new URL("../../../extension/", import.meta.url);
const names = ["worker.js", "indicator.js", "pages.js", "codes.js", "panel_link.js", "pages_read.js", "emulation.js",
  "pages_frames.js", "timing.js", "header_masks.js", "headers.js", "reload_gate.js", "netcapture.js", "pages_text.js",
  "cancel.js", "secret_text.js", "console_text.js", "console_read.js", "pages_pin.js", "panel_page.js", "pages_dom.js"];
const sources = Object.fromEntries(await Promise.all(names.map(async f => [f, await readFile(new URL(f, dir), "utf8")])));
export const VALUE = "CANARY-14102 one two", NAME = "X-Preview-Id", ORIGIN = "https://app.example.test";
export const email = "qa@example.org";
const key = "a".repeat(64), id = "jabfhcolknbbdajilgpficniedhcfahc";
export const plain = v => JSON.parse(JSON.stringify(v));
export const settle = async (n = 30) => { for (let i = 0; i < n; i++) await new Promise(r => setImmediate(r)); };
export function gate() {
  let open;
  const wait = new Promise(done => { open = done; });
  return {wait, open};
}
// Timers and Date.now in virtual milliseconds. `step` lets pending work finish, then fires the next timer due by `end`.
function clock() {
  const timers = new Map();
  let serial = 0, now = 1e6;
  return {
    now:() => now,
    setTimeout(fn, ms = 0) { timers.set(++serial, {fn, at:now + ms}); return serial; },
    clearTimeout:t => { timers.delete(t); },
    async step(end) {
      await settle();
      const [t, due] = [...timers].filter(([, x]) => x.at <= end).sort((a, b) => a[1].at - b[1].at)[0] ?? [];
      if (!due) { now = Math.max(now, end); return false; }
      timers.delete(t);
      now = Math.max(now, due.at);
      due.fn();
      return true;
    }};
}
function event() {
  const fns = new Set();
  return {addListener:fn => fns.add(fn), removeListener:fn => fns.delete(fn),
    fire:(...args) => Promise.all([...fns].map(fn => fn(...args)))};
}

// `patch(file, text)` edits a source, to show that a test needs the guard it takes out. `rules` are leftovers of an
//   earlier worker run, and `local` is the local storage it left; `slow` stalls the first check of the rules.
export async function worker({rules = [], userAgent = "Mozilla/5.0 Chrome/148.0.0.0", patch = (_, text) => text,
  failSweep = 0, slow = null, api = true, local = {}, broken = {}, tabError = null} = {}) {
  const w = {rules:structuredClone(rules), order:[], sent:[], logs:[], tabError, tabs:new Set([7, 8]), hosts:true,
    grants:{"g-1":{scope:"profile", tab:null}, "g-2":{scope:"profile", tab:null}},
    attached:new Map(), stall:slow ? {list:slow} : {}, fail:{}, overlap:0, stored:[], standing:[]};
  // What the local storage holds. `broken.get`, `broken.set`: how many calls for the header marks fail, or a promise
  //   that they wait for.
  w.disk = {pairing:{profile:"p", email, key}, ...structuredClone(local)};
  w.broken = broken;
  const breaks = async (key, call) => {
    const how = key === "header_tabs" ? w.broken[call] : 0;
    if (typeof how === "object") await how;
    else if (how) { w.broken[call]--; throw new Error(`Chrome says ${VALUE}`); }
  };
  const time = clock();
  let changing = 0, sweeps = failSweep;
  const step = async name => {
    w.order.push(name);
    if (w.stall[name]) await w.stall[name];
    if (w.fail[name]) { w.fail[name]--; throw new Error(`Chrome says ${VALUE} at https://secret.example.test/`); }
  };
  const store = (area, data) => ({
    setAccessLevel:async () => {},
    get:async keys => (await breaks(keys, "get"), Object.fromEntries([keys].flat().map(k => [k, structuredClone(data[k])]))),
    set:async more => { await breaks(Object.keys(more)[0], "set"); w.stored.push([area, structuredClone(more)]); Object.assign(data, structuredClone(more)); },
    remove:async keys => { for (const k of [keys].flat()) delete data[k]; }});
  w.session = {incarnation:"epoch-1", grants:w.grants};
  const ports = [];
  const connectNative = () => {
    w.order.push("connect");
    w.standing.push(w.rules.length); // The rules in force as each port opens.
    const port = {onMessage:event(), onDisconnect:event(), postMessage:m => w.sent.push(plain(m)),
      disconnect(){ this.closed = true; }};
    ports.push(port);
    return port;
  };
  const debug = {onEvent:event(), onDetach:event(), getTargets:async () => [],
    async attach({tabId}) {
      if (w.stall.attach) await w.stall.attach;
      if (w.attached.has(tabId)) throw new Error("Another debugger is already attached to the tab.");
      w.order.push("attach"); w.attached.set(tabId, {network:false, bypass:false});
    },
    async detach({tabId}) { w.order.push("detach"); if (!w.attached.delete(tabId)) throw new Error("not attached"); },
    async sendCommand(target, method, params) {
      const at = w.attached.get(target.tabId);
      if (!at) throw new Error("not attached");
      if (w.stall[method]) await w.stall[method];
      if (target.sessionId) return {};
      if (method === "Network.enable") at.network = true;
      if (method === "Network.disable") at.network = at.bypass = false;
      if (method === "Network.setBypassServiceWorker" && at.network) at.bypass = params.bypass;
      if (method === "Network.getResponseBody") return {body:w.body, base64Encoded:false};
      if (method === "Target.setAutoAttach" && params.autoAttach) w.traffic?.(debug.onEvent.fire);
      return {};
    }};
  const dnr = {
    async getSessionRules() {
      if (sweeps > 0) { sweeps--; throw new Error(`Chrome says ${VALUE}`); }
      await step("list");
      return structuredClone(w.rules);
    },
    // Chrome applies one call at a time; two of ours under way together are the overlap the queue prevents.
    async updateSessionRules({removeRuleIds = [], addRules = []}) {
      w.overlap = Math.max(w.overlap, ++changing);
      try {
        await step(addRules.length ? "install" : "remove");
        if (w.kept && !addRules.length) return; // Answered, and the rules stand all the same.
        w.rules = [...w.rules.filter(r => !removeRuleIds.includes(r.id)), ...structuredClone(addRules)];
        if (w.landed && addRules.length) await w.landed;
      } finally { changing--; }
    }};
  const quiet = async () => {};
  const chrome = {debugger:debug, ...(api ? {declarativeNetRequest:dnr} : {}),
    runtime:{id, onMessage:event(), onStartup:event(), onInstalled:event(), getManifest:() => ({version:"0"}),
      reload(){}, connectNative},
    storage:{local:store("local", w.disk), session:store("session", w.session)},
    identity:{getProfileUserInfo:async () => { if (w.stall.identity) await w.stall.identity; return {email}; },
      onSignInChanged:event()},
    permissions:{contains:async () => w.hosts, getAll:async () => ({origins:[]}), remove:async () => true},
    scripting:{getRegisteredContentScripts:async () => [], unregisterContentScripts:quiet,
      executeScript:async ({func}) => {
        if (func?.name !== "pageProbe") throw new Error("no page");
        return [{documentId:"D1", result:[ORIGIN, "T", ORIGIN + "/", "visible"]}];
      }},
    alarms:{onAlarm:event(), create(){}}, action:{setBadgeText:quiet, setBadgeBackgroundColor:quiet, setTitle:quiet},
    tabs:{onRemoved:event(), onUpdated:event(), query:async () => [],
      get:async tab => { if (!w.tabs.has(tab)) throw new Error(w.tabError ?? `No tab with id: ${tab}.`); return {id:tab, windowId:1}; }}};
  const log = (...a) => w.logs.push(a.map(String).join(" "));
  const ctx = vm.createContext({chrome, crypto:webcrypto, TextEncoder, URL, navigator:{userAgent},
    console:{log, error:log, warn:log, info:log, debug:log},
    Date:class extends Date { static now() { return time.now(); } },
    setTimeout:time.setTimeout, clearTimeout:time.clearTimeout});
  ctx.importScripts = (...files) => {
    for (const f of files) vm.runInContext(f === "indicator.js" ? "globalThis.TrustyControlIndicator = {clearAll(){}, forget(){}};"
      : patch(f, sources[f]), ctx);
  };
  vm.runInContext(patch("worker.js", sources["worker.js"]), ctx);
  let serial = 0;
  const port = () => ports.at(-1);
  async function handshake() {
    // The hello waits on real cryptography, not on the virtual clock.
    for (let i = 0; i < 2000 && !w.sent.some(m => m.type === "hello"); i++) await new Promise(r => setTimeout(r, 1));
    const hello = w.sent.findLast(m => m.type === "hello"), nonce = "d".repeat(64);
    const data = JSON.stringify(["trusty-browser-native-v1", "broker", "chrome-extension://" + id, hello.profile,
      hello.email, hello.incarnation, hello.nonce, nonce]);
    await port().onMessage.fire({type:"challenge", proof:createHmac("sha256", key).update(data).digest("hex"), nonce});
    await port().onMessage.fire({ok:true, generation:"1", live:["g-1", "g-2"]});
    await settle();
  }
  // Lets `ms` virtual milliseconds go by.
  async function pass(ms) {
    for (const end = time.now() + ms; await time.step(end););
    await settle();
  }
  // Lets time go by until `check` holds; false after 15 virtual seconds. It looks between single turns first: a
  //   `send` still under way moves the clock to its end after about 60 turns, which would end a stalled step.
  async function until(check) {
    for (let i = 0; i < 25; i++) {
      if (check()) return true;
      await settle(1);
    }
    for (const end = time.now() + 15000; time.now() < end;) {
      await new Promise(r => setTimeout(r, 1));
      if (check()) return true;
      await time.step(Math.min(end, time.now() + 250));
    }
    return check();
  }
  // Waits for the port after a loss and completes its handshake; false when none opened.
  async function again() {
    const seen = ports.length;
    if (!await until(() => ports.length > seen)) return false;
    await handshake();
    return true;
  }
  // Sends one frame; resolves with its reply, or null when none came within the broker's 8 s (or `ms`).
  async function send(op, fields = {}, {grant = "g-1", ms = 7999} = {}) {
    const at = "c" + ++serial, reply = () => w.sent.findLast(m => m.id === at) ?? null;
    void port().onMessage.fire({id:at, op, email, grant, ...fields});
    const end = time.now() + ms;
    do { await settle(); } while (!reply() && time.now() < end && (await time.step(end), true));
    await settle();
    return reply();
  }
  return Object.assign(w, {ctx, chrome, port, handshake, again, send, pass, until,
    set:(tab = 7, headers = [{name:NAME, value:VALUE}], origin = ORIGIN, options) =>
      send("page_headers", {tab, origin, headers}, options),
    clear:(tab = 7, options) => send("page_headers", {tab, origin:null, headers:[]}, options),
    end:(grant = "g-1") => send("grant_end", {reason:"revoked", last:false}, {grant}),
    ofTab:tab => w.rules.filter(r => r.condition.tabIds.includes(tab)),
    drop:async () => { await port().onDisconnect.fire(); }});
}
export async function connected(options) {
  const w = await worker(options);
  await w.handshake();
  return w;
}
