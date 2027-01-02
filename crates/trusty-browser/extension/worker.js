importScripts("indicator.js", "pages.js", "codes.js", "panel_page.js", "panel_link.js");
// #14662: the hash of the extension files this code came from; `status` returns it. The manifest cannot prove it.
// Test: tests/js/assets_status.test.mjs `CODE_ID in worker.js and setup.js is the hash of the extension files`.
const CODE_ID = "470909c81db2efb8";
// #14102: header rules outlive the worker that set them, so each start removes them first; connect waits for it.
void TrustyHeaders.ready().catch(() => {});
chrome.tabs?.onRemoved?.addListener(tab => { TrustyCancel.closed(tab); TrustyControlIndicator.forget(tab); void TrustyHeaders.closed(tab); });
const origin = "chrome-extension://" + chrome.runtime.id;
let connection = null;
let connecting = false;
let ready = false;
let epoch = 0;
let retryMs = 250;
let timer;
// #11239: Connect waits here for the native port's acknowledgement after a fresh pairing.
let readyWaiters = [];

const storageReady = chrome.storage.local.setAccessLevel({accessLevel:"TRUSTED_CONTEXTS"});
// #13300: the Architect side panel rides the active native port; `send` refuses until the broker acknowledged.
const panel = TrustyPanelLink({origin, storageReady,
  send:frame => { if (!ready || !connection) return false; connection.postMessage(frame); return true; },
  architect:tab => TrustyControlIndicator.architect(tab), deniedFrames:tab => pageOps().deniedFrames(tab)});
// #13300: the side panel is off by default and enabled per tab by the popup's Open Architect click, so it
//   shows only in the tab the owner opened it for, never in every tab of every window.
void chrome.sidePanel?.setOptions({enabled:false}).catch(() => {});
// #11371: an attachment a previous worker run held (its emulation) is released at start; connect waits for
// it, so no act() attachment made under the new connection is swept.
const swept = TrustyEmulation.sweep().catch(() => {});
// #11363: a self-reload clears storage.session; a one-shot storage.local handoff, written just before
// chrome.runtime.reload() and consumed here, keeps the browser incarnation so the grant survives a
// republish. A real browser restart finds no fresh handoff and gets a new incarnation.
const HANDOFF_MS = 60000;
const lifetime = (async () => {
  const {incarnation} = await chrome.storage.session.get("incarnation");
  if (incarnation) return incarnation;
  await storageReady;
  const {reload_incarnation:handoff} = await chrome.storage.local.get("reload_incarnation");
  if (handoff !== undefined) await chrome.storage.local.remove("reload_incarnation");
  const carried = typeof handoff?.incarnation === "string" && handoff.incarnation &&
    Number.isFinite(handoff.at) && Date.now() - handoff.at >= 0 && Date.now() - handoff.at < HANDOFF_MS;
  const fresh = carried ? handoff.incarnation : crypto.randomUUID();
  // #12639: the grant table rides the same handoff; the broker's acknowledgement then prunes it to `live`.
  await chrome.storage.session.set({incarnation:fresh, ...(carried ? {grants:handedGrants(handoff.grants)} : {})});
  return fresh;
})();
// #12639: the rows a self-reload handed over, well-formed ones only ({scope, tab} under a `g-` id).
function handedGrants(table) {
  const rows = Object.entries(table && typeof table === "object" ? table : {});
  return Object.fromEntries(rows.filter(([grant, row]) => /^g-[0-9a-f]{1,64}$/.test(grant) &&
    (row?.scope === "profile" ? row.tab === null : row?.scope === "tab" && Number.isInteger(row.tab)))
    .map(([grant, row]) => [grant, {scope:row.scope, tab:row.tab}]));
}
const report = status => chrome.storage.session.set({status});
async function identity() {
  const {email} = await chrome.identity.getProfileUserInfo({accountStatus:"ANY"});
  if (!email) throw new Error("No signed-in Chrome account");
  return email.trim().toLowerCase();
}

const bytes = new TextEncoder();
const hex = buffer => Array.from(new Uint8Array(buffer), x => x.toString(16).padStart(2, "0")).join("");
const isHex = value => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
function transcript(role, hello, nonce) {
  return bytes.encode(JSON.stringify(["trusty-browser-native-v1",role,origin,
    hello.profile,hello.email,hello.incarnation,hello.nonce,nonce]));
}
function settleReady(ok) {
  ready = ok;
  if (!ok) { panel.closed(); return; } // #13300: open panel requests fail as NotConnected.
  for (const resolve of readyWaiters.splice(0)) resolve();
}
// Resolves once the broker acknowledged this worker's hello; refuses after `ms` without one.
function online(ms = 5000) {
  if (ready) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const wait = setTimeout(() => {
      readyWaiters = readyWaiters.filter(item => item !== done);
      reject(new Error("BrowserDisconnected"));
    }, ms);
    const done = () => { clearTimeout(wait); resolve(); };
    readyWaiters.push(done);
  });
}
// #11363: the asset stamp this worker runs, written into the manifest by `trusty-browser extension-path`.
function loadedAssets() {
  const name = chrome.runtime.getManifest?.()?.version_name;
  return typeof name === "string" && name.includes("+") ? name.split("+").pop() : null;
}
// #12982: the stamp the broker sent in this link's acknowledgement or refusal, for the popup's `status`. A new
//   hello, the broker closing the port, reconnect() and the worker's own drop() clear it, except that a refusal's
//   stamp stays until the next hello; a malformed one is null.
// Test: tests/js/assets_status.test.mjs `status carries the stamp of the acknowledgement and none after the port closes`,
//   `a link the worker drops itself keeps no stamp`, `a new handshake drops the earlier stamp before its own
//   acknowledgement`, `a refused handshake's stamp is kept until the next hello`.
let expectedAssets = null;
// Why: #11529 — a handshake that timed out or closed before the acknowledgement was written to storage.session
//   only, which the popup never reads, so the owner saw an empty popup.
// What: the text of the last pairing that ended before the acknowledgement without a refusal: a timeout, a close,
//   a bad broker proof or malformed reply, or a failure before the hello. The acknowledgement, a refusal and a
//   completed unpair clear it. The popup `status` reply carries it as `pairing_error` (null when none).
// Test: tests/extension/test_worker_pairing.mjs `the popup status carries a pairing that timed out or closed`,
//   `a bad broker proof or a failure before the hello is carried in the popup status`,
//   `an acknowledgement, a refusal and an unpair each clear the pairing failure`.
let pairingFailure = null;
// #11529: a failed pairing message names the cause and the remedy.
const pairingFailed = cause => "Pairing failed (" + cause + "). After an upgrade, reload the extension at chrome://extensions.";
const keepAssets = stamp => { expectedAssets = typeof stamp === "string" && /^[0-9a-f]{16}$/.test(stamp) ? stamp : null; };
// Why: Chrome keeps running the code it loaded, so republished assets need a reload (#11363).
// What: when the broker reports another stamp, reloads the extension at most once per stamp. The guard is
//   in storage.local, because the reload clears storage.session; the incarnation handoff, with the grant
//   table (#12639), is written last.
// Test: tests/test_worker.mjs `a stale asset stamp in the acknowledgement reloads the extension once`,
//   `a self-reload keeps the browser incarnation and a browser restart does not`; tests/js/grants.test.mjs
//   `a self-reload keeps the grant, so existing and new tabs keep their access`,
//   `a stale reload handoff restores no grant row`.
async function checkAssets(stamp) {
  if (typeof stamp !== "string" || !stamp || stamp === loadedAssets()) return;
  const {reloaded_for:done} = await chrome.storage.local.get("reloaded_for");
  if (done === stamp) return;
  await chrome.storage.local.set({reloaded_for:stamp});
  // #12639: the reload clears storage.session, so the grant table is handed over too; without its row the
  //   next page op answered UnknownGrant, the broker ended the grant and the host reach left every tab.
  const {grants = {}} = await chrome.storage.session.get("grants");
  await chrome.storage.local.set({reload_incarnation:{incarnation:await lifetime, at:Date.now(), grants}});
  chrome.runtime.reload();
}
function schedule() {
  clearTimeout(timer);
  timer = setTimeout(connect, retryMs);
  retryMs = Math.min(30000, 2 * retryMs);
}
async function connect() {
  if (connecting || connection) return;
  connecting = true;
  const generation = epoch;
  try {
    await TrustyHeaders.ready(); // #14102: no port while a leftover rule may stand.
    await storageReady;
    await swept;
    // #11239: a pairing credential says hello exactly as an enrollment one does.
    const {credential:enrollment} = await codes.stored();
    if (!enrollment) return;
    const email = await identity();
    const hello = {type:"hello", profile:enrollment.profile, email, incarnation:await lifetime,
      nonce:hex(crypto.getRandomValues(new Uint8Array(32)))};
    const key = await crypto.subtle.importKey("raw",bytes.encode(enrollment.key),
      {name:"HMAC",hash:"SHA-256"},false,["verify","sign"]);
    if (generation !== epoch) return;
    const port = chrome.runtime.connectNative("com.trusty.browser");
    connection = port;
    const valid = () => connection === port && epoch === generation;
    let phase = "challenge";
    // #11529: a handshake that never completes is shown, not silently retried.
    const timeout = setTimeout(() => {
      if (connection === port) {
        // #11529: the popup shows this failure too, not only the worker's session status.
        pairingFailure = "Pairing timed out: the broker did not answer. After an upgrade, reload the extension at chrome://extensions.";
        void report(pairingFailure);
      }
      drop();
    }, 5000);
    // Grants recorded after this hello survive the acknowledgement's prune.
    const fresh = codes.watchMints();
    const lost = () => { settleReady(false); codes.unwatch(fresh); };
    function drop() {
      if (connection !== port) return;
      connection = null;
      // #12982: Chrome fires no onDisconnect for a port the worker closes; only a refusal keeps its stamp.
      if (phase !== "refused") keepAssets(null);
      void TrustyControlIndicator.clearAll();
      void TrustyEmulation.resetAll(); void globalThis.TrustyTiming?.cancelAll(); void globalThis.TrustyNetCapture?.cancelAll(); void globalThis.TrustyConsoleRead?.cancelAll(); void TrustyHeaders.lost(); TrustyCancel.reset(); // #11371, #13486, #13580, #11213, #14102, #12983: nor any emulation, observation, capture, console read, header or cancelled tab.
      lost();
      clearTimeout(timeout);
      port.disconnect();
      schedule();
    }
    port.onDisconnect.addListener(() => {
      void chrome.runtime.lastError;
      if (connection === port) {
        connection = null;
        keepAssets(null); // #12982: a closed link expects nothing.
        void TrustyControlIndicator.clearAll();
        void TrustyEmulation.resetAll(); void globalThis.TrustyTiming?.cancelAll(); void globalThis.TrustyNetCapture?.cancelAll(); void globalThis.TrustyConsoleRead?.cancelAll(); void TrustyHeaders.lost(); TrustyCancel.reset(); // #11371, #13486, #13580, #11213, #14102, #12983: nor any emulation, observation, capture, console read, header or cancelled tab.
        lost();
        clearTimeout(timeout);
        // #11529: before the acknowledgement the failure is the pairing's, not an idle port.
        if (phase !== "active") { // #11529: the popup shows this failure too.
          pairingFailure = "Pairing failed: the broker closed the connection before acknowledging. After an upgrade, reload the extension at chrome://extensions.";
        }
        void report(phase === "active" ? "Disconnected. Retrying…" : pairingFailure);
        schedule();
      }
    });
    port.onMessage.addListener(async msg => {
      try {
        if (!valid()) return;
        // #11529: a refusal carries the published asset stamp; a worker that never gets an
        // acknowledgement still reloads when it runs other assets.
        if (msg?.ok === false && phase !== "active") {
          keepAssets(msg.assets); // #12982
          phase = "refused"; // #12982: drop() keeps this refusal's stamp until the next hello.
          pairingFailure = null; // #11529: the broker answered; an earlier silent failure no longer applies.
          await checkAssets(msg.assets);
          throw new Error("Pairing refused");
        }
        if (phase === "challenge") {
          phase = "checking";
          if (msg.type !== "challenge" || !isHex(msg.proof) || !isHex(msg.nonce)) throw new Error("Pairing refused");
          const signature = Uint8Array.from(msg.proof.match(/../g), byte => parseInt(byte, 16));
          if (!await crypto.subtle.verify("HMAC",key,signature,transcript("broker",hello,msg.nonce))) {
            throw new Error("Broker proof failed");
          }
          const proof = hex(await crypto.subtle.sign("HMAC",key,transcript("extension",hello,msg.nonce)));
          if (!valid()) return;
          phase = "ready";
          port.postMessage({type:"proof",proof});
          return;
        }
        if (phase === "ready") {
          if (msg.ok !== true || typeof msg.generation !== "string" || !msg.generation ||
              !Array.isArray(msg.live) || !msg.live.every(g => typeof g === "string")) throw new Error("Pairing refused");
          phase = "active";
          pairingFailure = null; // #11529
          retryMs = 250;
          clearTimeout(timeout);
          await codes.acknowledged(msg.live, fresh);
          await report("Connected as " + enrollment.profile);
          settleReady(true);
          keepAssets(msg.assets); // #12982
          await checkAssets(msg.assets);
          return;
        }
        // #13300: a `panel_reply` push carries op and no id; a frame with an id and no op answers a panel request
        //   (an unmatched one is dropped, since echoing it would make the broker refuse the port).
        if (phase === "active" && msg?.op === "panel_reply" && !("id" in msg)) { panel.push(msg); return; }
        if (phase === "active" && msg && typeof msg === "object" && !("op" in msg) && "id" in msg) {
          panel.response(msg);
          return;
        }
        if (phase !== "active" || !["string","number"].includes(typeof msg.id)) throw new Error("Unexpected message");
        let reply;
        // #11239: the workflow adapter ops (inspect, snapshot, click, lease_*) are gone with content.js.
        if (pageOps().handles(msg.op)) {
          try { reply = await pageOps().command(msg, valid); } catch (error) { reply = pageOps().failure(msg, error); }
        } else reply = {id:msg.id, ok:false, error:"InvalidOperation"};
        if (valid()) port.postMessage(reply);
      } catch (error) {
        if (valid()) {
          // #11529: a handshake that fails without a refusal (a bad proof, a malformed reply) is shown in the popup.
          if (phase !== "active" && phase !== "refused") pairingFailure = pairingFailed(error.message);
          void report(error.message);
          drop();
        }
      }
    });
    keepAssets(null); // #12982: a new handshake starts with no expected stamp.
    port.postMessage(hello);
  } catch (error) {
    pairingFailure = pairingFailed(error.message); // #11529: a failure before the hello is shown in the popup too.
    void report(error.message);
    schedule();
  } finally {
    connecting = false;
    if (generation !== epoch) schedule();
  }
}

function reconnect() {
  epoch++;
  settleReady(false);
  keepAssets(null); // #12982: the dropped link's stamp goes with it.
  void TrustyControlIndicator.clearAll();
  void TrustyEmulation.resetAll(); void globalThis.TrustyTiming?.cancelAll(); void globalThis.TrustyNetCapture?.cancelAll(); void globalThis.TrustyConsoleRead?.cancelAll(); void TrustyHeaders.lost(); TrustyCancel.reset(); // #11371, #13486, #13580, #11213, #14102, #12983: nor any emulation, observation, capture, console read, header or cancelled tab.
  const port = connection;
  connection = null;
  port?.disconnect();
  retryMs = 250;
  void connect();
}
function bootstrap(request) {
  return new Promise((resolve,reject) => {
    const port = chrome.runtime.connectNative("com.trusty.browser.enroll");
    let settled = false;
    const finish = (reply,error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timeout);
      port.disconnect();
      if (error) reject(error instanceof Error ? error : new Error(error)); else resolve(reply);
    };
    const timeout = setTimeout(() => finish(null,"Trusty Browser timed out. Reopen the popup to retry."),8000);
    port.onDisconnect.addListener(() => finish(null,chrome.runtime.lastError?.message || "Enrollment disconnected"));
    port.onMessage.addListener(reply => {
      if (reply?.ok === true && CODE_OPS.has(request.op)) return finish(reply,null);
      const error = new Error(typeof reply?.error === "string" ? reply.error : "Invalid enrollment reply");
      // Only the verified enrollment host can report a definitive protocol refusal.
      if (reply?.ok === false && typeof reply.error === "string") error.response = reply;
      finish(null,error);
    });
    port.postMessage(request);
  });
}

// #11239: the verified enroll channel carries pairing, Connect, the grant list and revoke; the workflow
// enroll ops are gone.
const CODE_OPS = new Set(["connect","grants","revoke_grant","revoke_grants","pair","unpair"]);
let originChain = Promise.resolve();
const origins = {
  remember(tab, value) {
    const step = originChain.then(async () => {
      const {origins:map = {}} = await chrome.storage.session.get("origins");
      await chrome.storage.session.set({origins:{...map, [tab]:value}});
    });
    originChain = step.catch(() => {});
    return step.catch(() => {});
  },
  async originOf(tab) {
    const {origins:map} = await chrome.storage.session.get("origins");
    return typeof map?.[tab] === "string" ? map[tab] : null;
  },
};
let pageCommands;
const pageOps = () => pageCommands ||= TrustyPages.commands({identity, ended:(grant, last) => codes.ended(grant, last),
  grant:async grant => (await codes.readTable())[grant] || null, ...origins,
  code:CODE_ID}); // #15003: `link_check` answers it.
const codes = TrustyCodes({bootstrap, identity, online, reconnect:() => reconnect()});
const codeTypes = ["status","connect","pair","unpair","grants","revoke_grant","revoke_grants"];
chrome.runtime.onMessage.addListener((msg,sender,reply) => {
  // #12983: the Cancel button of our own banner, in the top frame of the tab it stops; the tab is the sender's, never
  //   one a message names. Test: tests/js/cancel.test.mjs `only the banner of the tab itself cancels it`.
  if (sender.id === chrome.runtime.id && msg?.type === "trusty-cancel") {
    if (sender.frameId === 0 && Number.isInteger(sender.tab?.id)) TrustyCancel.cancel(sender.tab.id, msg);
    return;
  }
  if (panel.claims(msg, sender)) return panel.message(msg, reply); // #13300
  if (sender.id !== chrome.runtime.id || sender.url !== origin + "/setup.html" || !codeTypes.includes(msg?.type)) return;
  // Owner ruling Dqw 2026-11-16: the broker's reason code reaches the popup.
  const reason = error => /^[a-z_]{1,40}$/.test(error.response?.reason ?? "") ? {reason:error.response.reason} : {};
  // #12982: `status` also carries the stamp the broker expects (null when unknown). #14662: and this code's id.
  //   #11529: and the last pairing failure that had no refusal, so the popup shows it.
  const answer = result => msg.type === "status"
    ? {...result, expected_assets:expectedAssets, code:CODE_ID, pairing_error:pairingFailure} : result;
  storageReady.then(() => codes.setup(msg)).then(result => {
    if (msg.type === "unpair") pairingFailure = null; // #11529: no earlier pairing's failure outlives the unpair.
    reply(answer(result));
  },
    error => reply(answer({ok:false,error:error.message,...reason(error)})));
  return true;
});
// #12437: each start retires what the removed per-site features left (per-site host permissions, the
//   `site-*` scripts of #11239, the workflow `pending` record); it never throws and nothing waits for it.
void storageReady.catch(() => {}).then(() => codes.retireSiteAccess());
chrome.identity.onSignInChanged.addListener(reconnect);
chrome.runtime.onStartup.addListener(connect);
chrome.runtime.onInstalled.addListener(connect);
chrome.alarms.onAlarm.addListener(alarm => {
  // #11570: no quiet period ends a grant while the browser is open. #14102 N1: with the port open, the alarm still
  //   tries again to remove header rules that Chrome has not confirmed as gone.
  if (alarm.name === "reconnect") { TrustyHeaders.retry(); void connect(); }
});
chrome.alarms.create("reconnect", {periodInMinutes:1});
// A (re)started worker's table waits for the broker's acknowledgement, which prunes it.
void connect();
