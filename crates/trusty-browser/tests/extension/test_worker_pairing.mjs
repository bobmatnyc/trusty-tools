// A failed pairing handshake against the shipped worker (#11529): the extension in
// crates/trusty-browser/extension with mocked chrome APIs and a fake native port.
// Run: node --test crates/trusty-browser/tests/extension/
import assert from "node:assert/strict";
import {createHmac, webcrypto} from "node:crypto";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const dir = new URL("../../extension/", import.meta.url);
const names = ["worker.js", "pages.js", "pages_read.js", "codes.js", "emulation.js", "pages_frames.js", "panel_link.js",
  "timing.js", "netcapture.js", "pages_text.js", "header_masks.js", "headers.js", "cancel.js", "secret_text.js",
  "console_text.js", "console_read.js", "reload_gate.js", "pages_pin.js", "panel_page.js", "pages_dom.js"]; // #13486, #13580, #14053, #14102, #11213
const [source, ...rest] = await Promise.all(names.map(f => readFile(new URL(f, dir), "utf8")));
const scripts = {"pages.js":rest[0], "pages_read.js":rest[1], "codes.js":rest[2], "emulation.js":rest[3],
  "pages_frames.js":rest[4], "panel_link.js":rest[5], "timing.js":rest[6], "netcapture.js":rest[7], // #13300, #13486, #13580
  "pages_text.js":rest[8], "header_masks.js":rest[9], "headers.js":rest[10], "cancel.js":rest[11], "secret_text.js":rest[12], // #14102, #12983
  "console_text.js":rest[13], "console_read.js":rest[14], "reload_gate.js":rest[15], "pages_pin.js":rest[16], "panel_page.js":rest[17], "pages_dom.js":rest[18], // #11213, #14813
  "indicator.js":""};
const id = "jabfhcolknbbdajilgpficniedhcfahc";
const email = "qa@example.org", secret = "a".repeat(64);
const PAIRED = {pairing:{profile:"5f0c6b1e-2d4a-4c8e-9b7a-1e2f3a4b5c6d", email, key:secret}};

function event() {
  let cb;
  return {addListener(fn){cb = fn;}, fire(...args){return cb(...args);}};
}
const settle = async () => { for (let i = 0; i < 30; i++) await new Promise(r => setImmediate(r)); };

// A worker that has sent its hello and waits for the broker; `stamp` is the asset stamp it runs.
// `connectError` makes opening the native port throw, so the worker fails before its hello (#11529).
async function fixture({stamp, local:localSeed = PAIRED, connectError} = {}) {
  const sent = [], timers = new Map(); let serial = 0, reloads = 0;
  const sessionStore = {incarnation:"epoch-1"}, localStore = structuredClone(localSeed);
  const native = {onMessage:event(), onDisconnect:event(), postMessage(m){sent.push(m);}, disconnect(){this.closed = true;}};
  // #11529: the enroll channel the popup's `status` reads the grant list from; it lists none.
  const enroll = () => {
    const port = {onMessage:event(), onDisconnect:event(), disconnect(){},
      postMessage(){ setImmediate(() => port.onMessage.fire({ok:true, grants:[]})); }};
    return port;
  };
  const chrome = {
    runtime:{id, onConnect:event(), onMessage:event(), onStartup:event(), onInstalled:event(),
      getManifest:() => ({version:"0.2.0", version_name:"0.2.0+" + stamp}),
      reload(){ reloads++; },
      connectNative(name){
        if (name === "com.trusty.browser.enroll") return enroll();
        if (connectError) throw new Error(connectError);
        return native;
      }},
    storage:{
      local:{setAccessLevel:async()=>{},
        get:async keys => Object.fromEntries([keys].flat().map(k => [k, structuredClone(localStore[k])])),
        set:async data => { Object.assign(localStore, structuredClone(data)); },
        remove:async keys => { for (const k of [keys].flat()) delete localStore[k]; }},
      session:{get:async key => ({[key]:structuredClone(sessionStore[key])}),
        set:async data => { Object.assign(sessionStore, structuredClone(data)); }}},
    identity:{getProfileUserInfo:async()=>({email}), onSignInChanged:event()},
    scripting:{getRegisteredContentScripts:async () => [], unregisterContentScripts:async () => {}},
    alarms:{onAlarm:event(), create(){}}};
  const ctx = vm.createContext({chrome, crypto:webcrypto, TextEncoder, URL,
    TrustyControlIndicator:{clear(){}, clearAll(){}, grants:async () => {}},
    setTimeout:(fn, ms) => { timers.set(++serial, {fn, ms}); return serial; }, clearTimeout:t => timers.delete(t)});
  ctx.importScripts = (...files) => { for (const f of files) vm.runInContext(scripts[f], ctx); };
  vm.runInContext(source, ctx);
  await settle();
  if (!connectError) assert.equal(sent[0]?.type, "hello");
  // Answers the latest hello; `proof` replaces the broker's valid proof.
  const challenge = async ({proof} = {}) => {
    const hello = sent.filter(m => m.type === "hello").at(-1), nonce = "d".repeat(64);
    const data = JSON.stringify(["trusty-browser-native-v1", "broker", "chrome-extension://" + id,
      hello.profile, hello.email, hello.incarnation, hello.nonce, nonce]);
    await native.onMessage.fire({type:"challenge", proof:proof ?? createHmac("sha256", secret).update(data).digest("hex"), nonce});
  };
  // Fires the handshake timeout of the attempt in flight.
  const timeOut = async () => {
    const [[serialNo, t]] = [...timers].filter(([, t]) => t.ms === 5000);
    timers.delete(serialNo);
    await t.fn();
    await settle();
  };
  // Runs the reconnect the worker scheduled, which sends a new hello.
  const retry = async () => {
    const [serialNo, t] = [...timers].filter(([, t]) => t.fn.name === "connect").at(-1);
    timers.delete(serialNo);
    await t.fn();
    await settle();
  };
  // The reply the popup gets for `status`, as setup.html sends it.
  const status = () => new Promise(resolve => chrome.runtime.onMessage.fire({type:"status"},
    {id, url:"chrome-extension://" + id + "/setup.html"}, resolve));
  // Sends a popup message other than `status` and returns the worker's reply.
  const popupMessage = type => new Promise(resolve => chrome.runtime.onMessage.fire({type},
    {id, url:"chrome-extension://" + id + "/setup.html"}, resolve));
  return {native, sent, timers, sessionStore, localStore, challenge, timeOut, retry, status, popupMessage,
    reloads:() => reloads};
}

test("a refusal that names a newer asset stamp reloads the extension once", async () => {
  const f = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  await f.challenge();
  await f.native.onMessage.fire({ok:false, error:"Unauthorized", assets:"bbbbbbbbbbbbbbbb"});
  await settle();
  assert.equal(f.reloads(), 1);
  const same = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  await same.challenge();
  await same.native.onMessage.fire({ok:false, error:"Unauthorized", assets:"aaaaaaaaaaaaaaaa"});
  await settle();
  assert.equal(same.reloads(), 0, "the running assets match");
  // The reloaded worker still runs the old assets: a second mismatched refusal must not reload again.
  const again = await fixture({stamp:"aaaaaaaaaaaaaaaa", local:f.localStore});
  await again.challenge();
  await again.native.onMessage.fire({ok:false, error:"Unauthorized", assets:"bbbbbbbbbbbbbbbb"});
  await settle();
  assert.equal(again.reloads(), 0);
});

test("a pairing handshake that fails is shown, never silent", async () => {
  const quiet = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  const [handshakeTimer] = [...quiet.timers.values()].filter(t => t.ms === 5000);
  await handshakeTimer.fn();
  await settle();
  assert.match(quiet.sessionStore.status, /^Pairing timed out/);
  const closed = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  closed.native.onDisconnect.fire();
  await settle();
  assert.match(closed.sessionStore.status, /^Pairing failed/);
});

test("a disconnect after the acknowledgement is an ordinary retry", async () => {
  const f = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  await f.challenge();
  await f.native.onMessage.fire({ok:true, generation:"g1", live:[], assets:"aaaaaaaaaaaaaaaa"});
  await settle();
  f.native.onDisconnect.fire();
  await settle();
  assert.equal(f.sessionStore.status, "Disconnected. Retrying…");
});

// #11529 GAP: a paired handshake that timed out or closed with no refusal wrote only the worker's session status,
//   which the popup never reads, so the popup showed nothing.
test("the popup status carries a pairing that timed out or closed", async () => {
  const quiet = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  const [handshakeTimer] = [...quiet.timers.values()].filter(t => t.ms === 5000);
  await handshakeTimer.fn();
  await settle();
  const timedOut = await quiet.status();
  assert.equal(timedOut.ok, true);
  assert.match(timedOut.pairing_error, /^Pairing timed out: the broker did not answer/);

  const closed = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  closed.native.onDisconnect.fire();
  await settle();
  assert.match((await closed.status()).pairing_error, /^Pairing failed: the broker closed the connection/);

  const acked = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  await acked.challenge();
  await acked.native.onMessage.fire({ok:true, generation:"g1", live:[], assets:"aaaaaaaaaaaaaaaa"});
  await settle();
  assert.equal((await acked.status()).pairing_error, null, "an acknowledged pairing reports no failure");
});

// #11529 critic HIGH: a handshake that fails in the worker's own checks (a bad broker proof) ends without a refusal
//   too, so it is shown, and it replaces an older timeout's text; so is a failure before the hello.
test("a bad broker proof or a failure before the hello is carried in the popup status", async () => {
  const f = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  await f.timeOut();
  assert.match((await f.status()).pairing_error, /^Pairing timed out/);
  await f.retry();
  await f.challenge({proof:"0".repeat(64)});
  await settle();
  assert.match((await f.status()).pairing_error, /^Pairing failed \(Broker proof failed\)/);

  const unopened = await fixture({stamp:"aaaaaaaaaaaaaaaa", connectError:"Specified native messaging host not found."});
  assert.equal(unopened.sent.length, 0, "no hello when the port does not open");
  assert.match((await unopened.status()).pairing_error, /^Pairing failed \(Specified native messaging host not found\.\)/);
});

// #11529 critic MEDIUM/LOW: an acknowledgement, a refusal and a completed unpair each clear an earlier failure.
test("an acknowledgement, a refusal and an unpair each clear the pairing failure", async () => {
  const acked = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  await acked.timeOut();
  await acked.retry();
  await acked.challenge();
  await acked.native.onMessage.fire({ok:true, generation:"g1", live:[], assets:"aaaaaaaaaaaaaaaa"});
  await settle();
  assert.equal((await acked.status()).pairing_error, null, "acknowledgement");

  const refused = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  await refused.timeOut();
  await refused.retry();
  await refused.challenge();
  await refused.native.onMessage.fire({ok:false, error:"Unauthorized", assets:"aaaaaaaaaaaaaaaa"});
  await settle();
  assert.equal((await refused.status()).pairing_error, null, "refusal");

  const unpaired = await fixture({stamp:"aaaaaaaaaaaaaaaa"});
  await unpaired.timeOut();
  assert.equal((await unpaired.popupMessage("unpair")).ok, true);
  await settle();
  assert.equal(unpaired.localStore.pairing, undefined, "the unpair completed");
  assert.equal((await unpaired.status()).pairing_error, null, "unpair");
});
