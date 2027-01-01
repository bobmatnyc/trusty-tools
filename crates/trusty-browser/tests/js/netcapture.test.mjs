// #13580: the network capture (extension/netcapture.js) on a recording fake Chrome.
// The worker path runs through the real pages.js command table, so the recording covers every debugger call one
// page_capture_network makes: attach, Network.enable on the tab and on an auto-attached child iframe, the teardown
// and the detach. A canary sits in a request header, a Set-Cookie, a query value and a nested JSON body key.
// Run: node --test crates/trusty-browser/tests/js/netcapture.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const dir = new URL("../../extension/", import.meta.url);
const [readJs, cancelJs, emulationJs, framesJs, timingJs, masksJs, secretTextJs, gateJs, netcapJs, pinJs, pagesJs] = await Promise.all(
  ["pages_read.js", "cancel.js", "emulation.js", "pages_frames.js", "timing.js", "header_masks.js", "secret_text.js", "reload_gate.js", "netcapture.js", "pages_pin.js", "pages.js"]
    .map(f => readFile(new URL(f, dir), "utf8")));
const email = "qa@example.org";
const CANARY = "CANARY-13580-js";
const plain = value => JSON.parse(JSON.stringify(value));

// The traffic one capture sees: a top-level XHR with a JSON body, a child iframe's request, and an image.
function traffic(fire) {
  fire({tabId:7}, "Target.attachedToTarget", {sessionId:"S1", targetInfo:{type:"iframe"}, waitingForDebugger:false});
  fire({tabId:7}, "Target.attachedToTarget", {sessionId:"S2", targetInfo:{type:"service_worker"}});
  fire({tabId:7}, "Network.requestWillBeSentExtraInfo", {requestId:"r1", headers:{Cookie:`sid=${CANARY}`}});
  fire({tabId:7}, "Network.requestWillBeSent", {requestId:"r1", timestamp:10, type:"XHR",
    request:{url:`https://api.example.test/v1/plan?token=${CANARY}&hotel=42#${CANARY}`, method:"POST",
      headers:{Authorization:`Bearer ${CANARY}`, Accept:"application/json", "Content-Type":"application/json"},
      postData:JSON.stringify({user:{profile:{api_token:CANARY, name:"ok"}}})}});
  fire({tabId:7}, "Network.responseReceived", {requestId:"r1", type:"XHR", response:{status:200, statusText:"OK",
    mimeType:"application/json", headers:{"Content-Type":"application/json"}}});
  fire({tabId:7}, "Network.responseReceivedExtraInfo", {requestId:"r1", headers:{"Set-Cookie":`sid=${CANARY}`}});
  fire({tabId:7}, "Network.loadingFinished", {requestId:"r1", timestamp:10.25, encodedDataLength:300});
  fire({tabId:7, sessionId:"S1"}, "Network.requestWillBeSent", {requestId:"c1", timestamp:10.1, type:"Fetch",
    request:{url:`https://frame.example.test/v1/rates?session=${CANARY}`, method:"GET", headers:{"X-CSRF-Token":CANARY}}});
  fire({tabId:7, sessionId:"S1"}, "Network.responseReceived", {requestId:"c1", type:"Fetch",
    response:{status:200, statusText:"OK", mimeType:"application/json", headers:{}}});
  fire({tabId:7, sessionId:"S1"}, "Network.loadingFinished", {requestId:"c1", timestamp:10.3, encodedDataLength:50});
  fire({tabId:7}, "Network.requestWillBeSent", {requestId:"i1", timestamp:10.2, type:"Image",
    request:{url:"https://api.example.test/v1/logo.png", method:"GET", headers:{}}});
  fire({tabId:7}, "Network.responseReceived", {requestId:"i1", type:"Image",
    response:{status:200, statusText:"OK", mimeType:"image/png", headers:{}}});
  fire({tabId:7}, "Network.loadingFinished", {requestId:"i1", timestamp:10.4, encodedDataLength:900});
}

// The real pages.js command table over a fake Chrome that records every debugger call and fires `events` once the
//   tab's auto-attach is on.
// #13580 fix3: `reject(target, method)` makes Chrome's promise reject with its own text (which can carry a URL);
//   `invalid(target, method)` throws synchronously, as Chrome's argument check does ("Error in invocation of ...").
function worker({busy = false, failEnable = false, events = traffic, bodies = {}, hang = false, timeout = setTimeout,
  reject = () => false, invalid = () => false, reload = null, slow = {}, lag = 0} = {}) {
  const calls = [];
  // #14546: how Chrome answers Page.reload. `reload.method` is the method that made the page. Chrome names the
  //   reload's loader id (Page.frameStartedNavigating), then its request in the top frame F1 waits for
  //   Fetch.continueRequest while Fetch is on. `reload.first` lists requests of the page itself, {method, url}, that
  //   Chrome shows just before. `served` lists what reached the server. Fetch.disable and a detach let every waiting
  //   request go, Page.stopLoading drops them and a reload still on its way. `reload.dialog` asks before the page is
  //   left. `left` is what was on at each detach, which also ends the hold and the bypass.
  //   `lag` is how many ms each debugger call takes to reach Chrome. `network` is Network.enable, without which the
  //   bypass has no effect; `sound` is whether both were on at each Page.reload. `attached` is the attachment.
  const net = {fetch:false, bypass:false, held:new Map(), served:[], dialog:false, left:[], due:null, network:false, sound:[], attached:false,
    get waiting() { return this.held.size ? [...this.held.values()].map(r => r.request.method).join() : null; }};
  const serve = id => {
    const one = net.held.get(id);
    if (!one) return;
    net.held.delete(id);
    net.served.push(one.request.method);
    fire({tabId:7}, "Network.responseReceived", {requestId:id, type:"Document",
      response:{status:200, statusText:"OK", mimeType:"text/html", headers:{}}});
    fire({tabId:7}, "Network.loadingFinished", {requestId:id, timestamp:20.1, encodedDataLength:10});
    fire({tabId:7}, "Page.loadEventFired", {timestamp:20.2});
  };
  const letGo = () => { for (const id of [...net.held.keys()]) serve(id); };
  function navigate(id, navigationType, request) {
    fire({tabId:7}, "Page.frameStartedNavigating", {frameId:"F1", loaderId:id, navigationType, url:request.url});
    net.held.set(id, {request});
    fire({tabId:7}, "Network.requestWillBeSent", {requestId:id, frameId:"F1", timestamp:20, type:"Document", request});
    if (net.fetch) {
      fire({tabId:7}, "Fetch.requestPaused", {requestId:"p-" + id, networkId:id, frameId:"F1", resourceType:"Document", request});
    } else serve(id);
  }
  function reloaded() {
    if (!reload || reload.silent) return;
    if (reload.dialog) {
      net.dialog = true;
      fire({tabId:7}, "Page.javascriptDialogOpening", {type:"beforeunload", message:"", url:"https://app.example.test/x"});
      return;
    }
    for (const [i, own] of (reload.first ?? []).entries()) navigate(`own${i}`, "differentDocument", {headers:{}, ...own});
    if (reload.method) navigate("doc", "reload", {url:"https://app.example.test/x", method:reload.method, headers:{}});
  }
  const listeners = {event:new Set(), detach:new Set()};
  const fire = (...args) => { for (const fn of listeners.event) fn(...args); };
  const hook = set => ({addListener:fn => set.add(fn), removeListener:fn => set.delete(fn)});
  const lagged = () => lag > 0 ? new Promise(done => setTimeout(done, lag)) : null;
  async function answer(target, method, params) {
    calls.push(["cdp", method, target.sessionId ?? null, params]);
    if (reject(target, method)) throw new Error(`Cannot access contents of url "https://secret.example.test/${CANARY}"`);
    if (failEnable && method === "Network.enable" && !target.sessionId) throw new Error("boom");
    if (method === "Target.setAutoAttach" && !target.sessionId && params.autoAttach) {
      setTimeout(() => events(fire), 0);
    }
    await lagged();
    if (method === "Network.enable" && !target.sessionId) net.network = true;
    if (method === "Network.disable" && !target.sessionId) net.network = net.bypass = false; // Chrome drops the bypass.
    if (method === "Page.reload") net.sound.push(net.network && net.bypass);
    await slow[method]; // Chrome carries the command out and answers it late.
    if (method === "Page.getFrameTree") return {frameTree:{frame:{id:"F1"}}};
    if (method === "Network.setBypassServiceWorker") net.bypass = params.bypass;
    if (method === "Fetch.enable") net.fetch = true;
    if (method === "Fetch.disable") { net.fetch = false; letGo(); }
    if (method === "Fetch.continueRequest") serve(params.requestId.slice(2));
    if (method === "Fetch.failRequest") net.held.delete(params.requestId.slice(2));
    if (method === "Page.stopLoading") { clearTimeout(net.due); net.held.clear(); }
    if (method === "Page.handleJavaScriptDialog") net.dialog = false;
    if (method === "Page.reload") { net.bypassed = net.bypass; net.due = setTimeout(reloaded, reload?.delay ?? 0); }
    if (method === "Network.getResponseBody") {
      if (hang) return new Promise(() => {});
      const body = bodies[params.requestId] ?? JSON.stringify({rates:[1, 2], auth:{password:CANARY}});
      return {body, base64Encoded:false};
    }
    return {};
  }
  const chrome = {
    tabs:{get:async id => ({id})},
    debugger:{
      attach:async ({tabId}) => { calls.push(["attach", tabId]); if (busy) throw new Error("Cannot attach to this target");
        await lagged();
        net.attached = true;
      },
      detach:async ({tabId}) => {
        calls.push(["detach", tabId]);
        await lagged();
        net.left.push([net.fetch, net.bypass]);
        net.fetch = net.bypass = net.network = net.attached = false;
        letGo();
      },
      // MV3: a Promise when no callback is passed, but an argument Chrome's schema refuses throws before any Promise.
      sendCommand:(target, method, params) => {
        if (invalid(target, method)) {
          throw new TypeError("Error in invocation of debugger.sendCommand(debugger.DebuggerSession target, string method)");
        }
        return answer(target, method, params);
      },
      onEvent:hook(listeners.event), onDetach:hook(listeners.detach),
    },
    scripting:{executeScript:async ({func}) => {
      if (func.name === "pageProbe") return [{documentId:"D1", result:["https://app.example.test", "T", "https://app.example.test/x", "visible"]}];
      throw new Error("unexpected " + func.name);
    }},
  };
  const ctx = vm.createContext({chrome, URL, TextEncoder, TextDecoder, Date, crypto, setTimeout:timeout, clearTimeout});
  for (const source of [readJs, cancelJs, emulationJs, framesJs, timingJs, masksJs, secretTextJs, gateJs, netcapJs, pinJs, pagesJs]) vm.runInContext(source, ctx);
  const cmds = ctx.TrustyPages.commands({identity:async () => email, grant:async () => ({scope:"profile"}),
    ended:async () => {}, remember:async () => {}, originOf:async () => null});
  const send = async frame => {
    try { return plain(await cmds.command(frame)); } catch (error) { return plain(cmds.failure(frame, error)); }
  };
  const capture = extra => send({id:"c1", op:"page_capture_network", email, grant:"g-1", tab:7, document:"D1",
    window_ms:60, until:"window", include_bodies:false, url_filter:null, max_body_bytes:2097152, reload:false, ...extra});
  const fetch = (capture, from, grant = "g-1", offset = 0) =>
    send({id:"f1", op:"page_capture_fetch", email, grant, tab:7, capture, from, offset});
  const cdp = method => calls.filter(([k, m]) => k === "cdp" && m === method);
  return {ctx, cmds, calls, listeners, capture, fetch, cdp, send, chrome, net};
}

async function drain(w, started) {
  const out = [];
  let from = 0;
  while (from < started.entries) {
    const reply = await w.fetch(started.capture, from);
    assert.equal(reply.ok, true, JSON.stringify(reply));
    out.push(...reply.result.entries);
    from = reply.result.next;
  }
  return out;
}

test("the extension pass strips a canary from headers, the query and a nested JSON body", () => {
  const {ctx} = worker();
  const cap = ctx.TrustyNetCapture;
  const headers = plain(cap.maskHeaders({Authorization:`Bearer ${CANARY}`, "set-cookie":`a=${CANARY}`,
    "X-Amz-Security-Token":CANARY, Referer:`https://a.test/p?session=${CANARY}`, Accept:"text/html",
    "X-Note":`token=${CANARY}`}));
  assert.ok(!JSON.stringify(headers).includes(CANARY), JSON.stringify(headers));
  assert.equal(headers.Accept, "text/html");
  assert.equal(cap.maskUrl(`https://u:${CANARY}@h.test/a?x=1&token=${CANARY}&flag#${CANARY}`),
    "https://h.test/a?x=1&token=[REDACTED]&flag");
  const {body} = cap.maskBody(JSON.stringify({a:{b:[{Password:CANARY, keep:"v"}]}, csrf_token:CANARY}), "application/json");
  assert.ok(!body.includes(CANARY), body);
  assert.ok(body.includes('"keep":"v"'), body);
  assert.ok(!cap.scrubText(`grant_type=x&access_token=${CANARY}&n=1`).includes(CANARY));
  assert.ok(!cap.scrubText(`Authorization: Bearer ${CANARY}`).includes(CANARY));
});

test("a capture records the tab and a child iframe and detaches", async () => {
  const w = worker();
  const started = await w.capture({});
  assert.equal(started.ok, true, JSON.stringify(started));
  assert.equal(started.result.entries, 3);
  const entries = await drain(w, started.result);
  const text = JSON.stringify(entries);
  assert.ok(!text.includes(CANARY), text);
  assert.deepEqual(entries.map(e => e.target).sort(), ["iframe", "tab", "tab"]);
  assert.ok(entries.every(e => e.request_body === null && e.response_body === null), "no bodies unless asked");
  assert.equal(entries.find(e => e.url.includes("plan")).url, "https://api.example.test/v1/plan?token=[REDACTED]&hotel=42");
  // The tab and the child iframe had Network enabled; the service worker was detached, not captured.
  const auto = w.cdp("Target.setAutoAttach").find(([, , s]) => s === null);
  assert.deepEqual(plain(auto[3]), {autoAttach:true, waitForDebuggerOnStart:false, flatten:true});
  assert.deepEqual(w.cdp("Network.enable").map(([, , s]) => s), [null, "S1"]);
  assert.ok(w.cdp("Target.detachFromTarget").some(([, , , p]) => p.sessionId === "S2"));
  // Teardown: Network off on both sessions, the child detached, the tab detached, no listener left.
  assert.deepEqual(w.cdp("Network.disable").map(([, , s]) => s).sort(), [null, "S1"].sort());
  assert.equal(w.calls.filter(([k]) => k === "detach").length, 1);
  assert.equal(w.listeners.event.size + w.listeners.detach.size, 0);
  // The last batch freed the buffer.
  assert.equal((await w.fetch(started.result.capture, 0)).error, "InvalidRequest");
});

// #13580: the status text and the failure text pass the rules of text in the extension too.
test("the text fields of an entry follow the text rules", async () => {
  const w = worker({events:fire => {
    const request = {url:"https://api.example.test/v1/a", method:"GET", headers:{}};
    fire({tabId:7}, "Network.requestWillBeSent", {requestId:"a1", timestamp:10, type:"XHR", request});
    fire({tabId:7}, "Network.responseReceived", {requestId:"a1", type:"XHR", response:{status:401,
      statusText:`password: ${CANARY} two`, mimeType:"application/json", headers:{}}});
    fire({tabId:7}, "Network.loadingFinished", {requestId:"a1", timestamp:10.1, encodedDataLength:5});
    fire({tabId:7}, "Network.requestWillBeSent", {requestId:"a2", timestamp:10, type:"XHR", request});
    fire({tabId:7}, "Network.loadingFailed", {requestId:"a2", timestamp:10.1,
      errorText:`net::ERR_FAILED ${"x ".repeat(50)}token ${CANARY} two`});
  }});
  const entries = await drain(w, (await w.capture({})).result);
  assert.equal(entries[0].status_text, "password: [REDACTED]");
  assert.equal(entries[0].mime_type, "application/json");
  assert.equal(entries[1].failed, `net::ERR_FAILED ${"x ".repeat(50)}token [REDACTED]`.slice(0, 128));
  assert.ok(!JSON.stringify(entries).includes("CANARY"), JSON.stringify(entries));
});

test("bodies need a url_filter, follow it, and skip non-JSON types", async () => {
  const w = worker();
  assert.equal((await w.capture({include_bodies:true})).error, "InvalidRequest");
  assert.equal(w.calls.filter(([k]) => k === "attach").length, 0, "nothing attached for a refused request");
  const started = await w.capture({include_bodies:true, url_filter:"/v1/"});
  const entries = await drain(w, started.result);
  const text = JSON.stringify(entries);
  assert.ok(!text.includes(CANARY), text);
  const xhr = entries.find(e => e.url.includes("plan"));
  assert.ok(xhr.response_body.includes("rates"), JSON.stringify(xhr));
  assert.ok(xhr.request_body.includes('"name":"ok"'), JSON.stringify(xhr));
  assert.equal(entries.find(e => e.url.includes("logo")).body_skipped, "not_json");
  assert.ok(!w.cdp("Network.getResponseBody").some(([, , , p]) => p.requestId === "i1"), "an image body was read");
  const filtered = worker();
  const only = await filtered.capture({include_bodies:true, url_filter:"/v1/rates"});
  assert.equal(only.result.entries, 1);
  await filtered.ctx.TrustyNetCapture.cancelAll(); // frees the unfetched buffer and its timer
});

test("the debugger is released on every exit path", async () => {
  const failing = worker({failEnable:true});
  const reply = await failing.capture({});
  assert.equal(reply.ok, false);
  assert.equal(failing.calls.filter(([k]) => k === "detach").length, 1);
  assert.equal(failing.listeners.event.size + failing.listeners.detach.size, 0);
  const cancelled = worker({events:() => {}});
  const pending = cancelled.capture({window_ms:60000});
  await new Promise(done => setTimeout(done, 50));
  await cancelled.ctx.TrustyNetCapture.cancelGrant("g-1");
  const ended = await pending;
  assert.equal(ended.error, "BrowserDisconnected");
  assert.equal(ended.reason, "capture_cancelled");
  assert.equal(cancelled.calls.filter(([k]) => k === "detach").length, 1);
  const lost = worker({events:fire => { void fire; }});
  const running = lost.capture({window_ms:60000});
  await new Promise(done => setTimeout(done, 50));
  for (const fn of lost.listeners.detach) fn({tabId:7}, "canceled_by_user");
  const gone = await running;
  assert.equal(gone.reason, "debugger_detached");
  assert.equal(lost.listeners.event.size, 0);
});

test("a busy debugger is DebuggerBusy, not a hang", async () => {
  const w = worker({busy:true});
  const started = Date.now();
  const reply = await w.capture({window_ms:60000});
  assert.equal(reply.error, "DebuggerBusy", JSON.stringify(reply));
  assert.ok(Date.now() - started < 5000, "the refusal waited on the window");
  assert.equal(w.listeners.event.size, 0);
});

test("batches stay under the native frame and free the buffer", async () => {
  const big = JSON.stringify({rows:"x".repeat(200000)});
  const many = fire => {
    for (let i = 0; i < 12; i++) {
      const p = {requestId:`b${i}`, timestamp:10 + i / 100, type:"XHR",
        request:{url:`https://api.example.test/v1/item/${i}`, method:"GET", headers:{}}};
      fire({tabId:7}, "Network.requestWillBeSent", p);
      fire({tabId:7}, "Network.responseReceived", {requestId:`b${i}`, type:"XHR",
        response:{status:200, statusText:"OK", mimeType:"application/json", headers:{}}});
      fire({tabId:7}, "Network.loadingFinished", {requestId:`b${i}`, timestamp:11, encodedDataLength:big.length});
    }
  };
  const bodies = Object.fromEntries(Array.from({length:12}, (_, i) => [`b${i}`, big]));
  const w = worker({events:many, bodies});
  const started = await w.capture({include_bodies:true, url_filter:"/v1/"});
  assert.equal(started.result.entries, 12);
  assert.equal(started.result.truncated, false, "a body under max_body_bytes is kept whole");
  let from = 0, rounds = 0;
  while (from < 12) {
    const reply = await w.fetch(started.result.capture, from);
    assert.ok(new TextEncoder().encode(JSON.stringify(reply)).length < 1024 * 1024);
    assert.ok(reply.result.entries.every(e => e.response_body === big), "a body was changed");
    from = reply.result.next;
    rounds += 1;
  }
  assert.ok(rounds > 1, "one batch carried everything");
  assert.equal((await w.fetch(started.result.capture, 0)).error, "InvalidRequest");
  assert.equal((await w.fetch(started.result.capture, 0, "g-2")).error, "InvalidRequest");
});

// #13580 review round: each test below names the review item it closes and failed against 9aae907951.
const JWT = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl";
const leaked = (text, secrets) => secrets.filter(s => String(text).includes(s));
// One request with a request body of `type` and a JSON response, for the capture-level body tests.
const posted = (type, postData, url = "https://api.example.test/v1/x") => fire => {
  fire({tabId:7}, "Network.requestWillBeSent", {requestId:"p1", timestamp:10, type:"XHR",
    request:{url, method:"POST", headers:{"Content-Type":type}, postData}});
  fire({tabId:7}, "Network.responseReceived", {requestId:"p1", type:"XHR",
    response:{status:200, statusText:"OK", mimeType:"application/json", headers:{}}});
  fire({tabId:7}, "Network.loadingFinished", {requestId:"p1", timestamp:10.1, encodedDataLength:10});
};

test("S1: short secret keys and JWT-shaped values are masked everywhere", () => {
  const cap = worker().ctx.TrustyNetCapture;
  // #13580 R6: code and key are masked over an opaque value; a plain word under them is kept (see the R6 test).
  // Built at runtime so no key-shaped `key:"…"` literal lands in the source.
  const opaque = ["ky", "13580+Zx9"].join("/");
  const {body} = cap.maskBody(JSON.stringify({access:JWT, refresh:"rf-13580", jwt:"jw-13580", sid:"S3SSabc",
    pwd:"hunter2", pass:"ps-13580", code:"SplxlOBeZQQYbYS6WxSbIA-13580", code_verifier:"cv-13580", assertion:"as-13580",
    signature:"sg-13580", sig:"sh-13580", key:opaque, otp:"otp-13580", note:`see ${JWT} here`, keep:"v"}),
  "application/json");
  const secrets = ["eyJ", "rf-13580", "jw-13580", "S3SSabc", "hunter2", "ps-13580", "SplxlOBeZQQYbYS6WxSbIA", "cv-13580",
    "as-13580", "sg-13580", "sh-13580", "ky/13580", "otp-13580"];
  assert.deepEqual(leaked(body, secrets), [], body);
  assert.ok(body.includes('"keep":"v"'), body);
  assert.deepEqual(leaked(cap.scrubText(`token is ${JWT}`), ["eyJ"]), []);
  assert.deepEqual(leaked(JSON.stringify(plain(cap.maskHeaders({"X-Note":JWT}))), ["eyJ"]), []);
  assert.deepEqual(leaked(cap.maskUrl(`https://a.test/v1/u/${JWT}/x`), ["eyJ"]), []);
});

test("S3: the header denylist covers passw, jwt, key, signature, credential, bearer and sec-websocket-protocol", () => {
  const cap = worker().ctx.TrustyNetCapture;
  for (const name of ["x-password", "cf-access-jwt-assertion", "x-access-key", "x-amz-signature", "X-Credential",
    "x-bearer", "Sec-WebSocket-Protocol"]) assert.ok(cap.headerDenied(name), name);
  const out = JSON.stringify(plain(cap.maskHeaders({"x-amzn-oidc-data":JWT, "Sec-WebSocket-Protocol":"bearer, wsp-13580"})));
  assert.deepEqual(leaked(out, ["eyJ", "wsp-13580"]), [], out);
});

test("S4: the HTTP/2 :path pseudo-header is masked like the request URL", () => {
  const cap = worker().ctx.TrustyNetCapture;
  const out = plain(cap.maskHeaders({":path":"/a?sid=abc123&x=1"}));
  assert.equal(out[":path"], "/a?sid=[REDACTED]&x=1");
});

test("S5: URL-shaped strings inside bodies get URL masking", () => {
  const cap = worker().ctx.TrustyNetCapture;
  const {body:json} = cap.maskBody(JSON.stringify({next:"https://s3.test/o?X-Amz-Signature=sg1-13580&sig=sg2-13580"}),
    "application/json");
  // #13580 R6: a query value is masked under a secret name or as a token, not because it is a query value.
  const text = cap.scrubText("see https://h.test/p?a=1&token=qv-13580 now");
  assert.deepEqual(leaked(json + text, ["sg1-13580", "sg2-13580", "qv-13580"]), [], json + text);
});

test("S6: path parameters, token-shaped path segments and bare query tokens are masked", () => {
  const cap = worker().ctx.TrustyNetCapture;
  // #13580 R6: a 32-hex ID is kept; an opaque token mixes upper, lower and digits over 32 or more characters.
  const got = cap.maskUrl(`https://h.test/app;jsessionid=ABC123DEF456;lang=en/best-hotels/0123456789abcdef0123456789abcdef/${JWT}/Zk3aBcD1234efgh5678ijkl9012mnopQR?aBcD1234efgh5678ijkl9012mnopQRST&flag`);
  assert.deepEqual(leaked(got, ["ABC123DEF456", "eyJ", "Zk3aBcD", "aBcD1234efgh5678ijkl9012mnopQRST"]), [], got);
  assert.ok(got.includes("/app;jsessionid=[REDACTED];lang=en/best-hotels/0123456789abcdef0123456789abcdef/"), got);
  assert.ok(got.endsWith("&flag"), got);
});

test("S10: a JSON-looking body that does not parse is dropped and marked unparsed", async () => {
  const cap = worker().ctx.TrustyNetCapture;
  const deep = "[".repeat(150) + JSON.stringify({tokens:["dp-13580"]}) + "]".repeat(150);
  for (const [body, mime] of [['{"tokens":["tk-13580"],"auth":{"v":"av-13580"}', "application/json"],
    [')]}\'\n{"auth":{"v":"xs-13580"}', "application/json"], [deep, "application/json"]]) {
    assert.equal(cap.maskBody(body, mime).skipped, "unparsed", body.slice(0, 40));
  }
  const cut = '{"tokens":["tk-13580"],"auth":{"v":"av-13580"}';
  const w = worker({bodies:{p1:cut}, events:posted("application/json", '{"a":1')});
  const [entry] = await drain(w, (await w.capture({include_bodies:true, url_filter:"/v1/"})).result);
  assert.equal(entry.response_body, null, JSON.stringify(entry));
  assert.equal(entry.request_body, null, JSON.stringify(entry));
  assert.equal(entry.body_skipped, "unparsed", JSON.stringify(entry));
});

test("C1: a body read unsettled at the deadline, or started during the wait, is marked, never silently null", async () => {
  const events = fire => {
    posted("application/json", null)(fire);
    fire({tabId:7}, "Network.requestWillBeSent", {requestId:"late", timestamp:10, type:"XHR",
      request:{url:"https://api.example.test/v1/late", method:"GET", headers:{}}});
    fire({tabId:7}, "Network.responseReceived", {requestId:"late", type:"XHR",
      response:{status:200, statusText:"OK", mimeType:"application/json", headers:{}}});
    // The late request finishes while the capture already waits on the first body read.
    setTimeout(() => fire({tabId:7}, "Network.loadingFinished", {requestId:"late", timestamp:10.5, encodedDataLength:5}), 500);
  };
  const w = worker({hang:true, events});
  const started = await w.capture({include_bodies:true, url_filter:"/v1/", window_ms:100});
  assert.equal(started.result.truncated, true, JSON.stringify(started));
  const entries = await drain(w, started.result);
  for (const e of entries) {
    assert.equal(e.body_skipped, "unavailable", JSON.stringify(e));
    assert.equal(e.body_truncated, true, JSON.stringify(e));
  }
  assert.equal(entries.length, 2);
});

test("C3: past 2000 entries the rest are dropped as truncation, and an unfetched buffer expires after KEEP_MS", async () => {
  const many = fire => {
    for (let i = 0; i < 2001; i++) {
      fire({tabId:7}, "Network.requestWillBeSent", {requestId:`m${i}`, timestamp:10, type:"XHR",
        request:{url:`https://api.example.test/v1/m/${i}`, method:"GET", headers:{}}});
    }
  };
  // A fake timer: the KEEP_MS expiry is held here and fired by the test instead of after two minutes.
  const kept = [];
  const timeout = (fn, ms) => (ms === 120000 ? (kept.push(fn), kept.length) : setTimeout(fn, ms));
  const w = worker({events:many, timeout});
  const started = await w.capture({});
  assert.equal(started.result.entries, 2000);
  assert.equal(started.result.truncated, true);
  assert.equal(kept.length, 1, "no expiry timer was armed");
  assert.equal((await w.fetch(started.result.capture, 1999)).ok, true);
  const again = await w.capture({});
  kept[1]();
  assert.equal((await w.fetch(again.result.capture, 0)).error, "InvalidRequest", "the expired buffer was still held");
});

test("C4: a capture whose debugger attachment was lost and re-attached mid-capture is an error", async () => {
  const w = worker({events:() => {}});
  const running = w.capture({window_ms:300});
  await new Promise(done => setTimeout(done, 50));
  // Another op of ours detaches the tab and attaches it again; Chrome fires no onDetach for either.
  await w.ctx.chrome.debugger.detach({tabId:7});
  await w.ctx.chrome.debugger.attach({tabId:7}, "1.3");
  const reply = await running;
  assert.equal(reply.ok, false, JSON.stringify(reply));
  assert.equal(reply.error, "BrowserDisconnected", JSON.stringify(reply));
  assert.equal(reply.reason, "debugger_lost", JSON.stringify(reply));
});

// #13580 second round ("JSON bodies only"): each test below names the item it closes and failed against d5674b6397.
const MIB2 = 2 * 1024 * 1024;

test("R1: only JSON bodies are kept; XML, form, multipart, HTML and text bodies are skipped as not_json", async () => {
  const cap = worker().ctx.TrustyNetCapture;
  for (const mime of ["application/json", "application/json; charset=utf-8", "application/vnd.api+json",
    "application/problem+json;charset=UTF-8"]) assert.ok(cap.jsonMime(mime), mime);
  for (const mime of ["application/xml", "text/html", "application/x-www-form-urlencoded", "multipart/form-data; boundary=X",
    "text/plain", "text/json", "application/jsonp", "image/png", "", "application/+json"]) {
    assert.ok(!cap.jsonMime(mime), mime);
  }
  const multipart = "--XyZ\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nmp-13580\r\n--XyZ--\r\n";
  const bodies = [["application/xml", "<login><password>xml-13580</password></login>"],
    ["application/x-www-form-urlencoded", "user=a&password=form-13580"],
    ["multipart/form-data; boundary=XyZ", multipart],
    ["text/html", '<meta name="csrf-token" content="html-13580">']];
  for (const [mime, body] of bodies) assert.deepEqual(plain(cap.maskBody(body, mime)), {skipped:"not_json"}, mime);
  for (const [mime, body] of bodies) {
    const w = worker({events:posted(mime, body)});
    const entries = await drain(w, (await w.capture({include_bodies:true, url_filter:"/v1/"})).result);
    const text = JSON.stringify(entries);
    assert.deepEqual(leaked(text, ["xml-13580", "form-13580", "mp-13580", "html-13580"]), [], text);
    assert.equal(entries[0].request_body, null, text);
    assert.equal(entries[0].body_skipped, "not_json", text);
  }
  const html = worker({events:fire => {
    fire({tabId:7}, "Network.requestWillBeSent", {requestId:"h1", timestamp:10, type:"Document",
      request:{url:"https://api.example.test/v1/page", method:"GET", headers:{}}});
    fire({tabId:7}, "Network.responseReceived", {requestId:"h1", type:"Document",
      response:{status:200, statusText:"OK", mimeType:"text/html", headers:{}}});
    fire({tabId:7}, "Network.loadingFinished", {requestId:"h1", timestamp:10.1, encodedDataLength:10});
  }, bodies:{h1:'<meta name="csrf-token" content="html-13580">'}});
  const [page] = await drain(html, (await html.capture({include_bodies:true, url_filter:"/v1/"})).result);
  assert.equal(page.response_body, null);
  assert.equal(page.body_skipped, "not_json");
  assert.equal(html.cdp("Network.getResponseBody").length, 0, "a non-JSON body was read");
});

test("R2: a body of eyJ repeated to the 2 MiB cap is redacted in under 1 s", () => {
  const cap = worker().ctx.TrustyNetCapture;
  const run = "eyJ".repeat(Math.floor((MIB2 - 16) / 3));
  // The best of three runs counts, so a busy machine does not fail it.
  const times = [];
  const done = [1, 2, 3].some(() => {
    let started = performance.now();
    const out = cap.maskBody(JSON.stringify({v:run}), "application/json");
    const json = performance.now() - started;
    assert.ok(out.body.length > MIB2 - 32, "the body was not kept");
    started = performance.now();
    cap.scrubText(run);
    cap.maskHeaders({"X-Note":run.slice(0, 200000)});
    const text = performance.now() - started;
    times.push(`json ${json} ms, text ${text} ms`);
    return json < 1000 && text < 1000;
  });
  assert.ok(done, times.join("; "));
});

test("R3: secret names are normalized and short names match only as whole segments", () => {
  const cap = worker().ctx.TrustyNetCapture;
  for (const name of ["sess", "sessid", "PHPSESSID", "connect.sid", "ticket", "passphrase", "privateKey", "private-key",
    "saml", "SAMLResponse", "RelayState", "bearer", "otp", "totp", "mfa", "hmac", "psk", "pw", "pswd", "pword", "pin",
    "tkn", "user_pin", "pin_code", "userPin", "api.key", "Api-Key", "x_pw", "access_token"]) {
    assert.equal(cap.nameClass(name), "strong", name);
  }
  for (const name of ["opinion", "spinner", "keyboard", "shipping", "hotelId", "stayDate", "currency", "monkey",
    "passport", "barcode"]) assert.equal(cap.nameClass(name), null, name);
  for (const name of ["x-sid", "x-otp", "x-pw", "x-pass", "x-pwd", "x-ticket", "x-sso", "x-tkn", "X-Access-Key"]) {
    assert.ok(cap.headerDenied(name), name);
  }
  for (const name of ["Accept", "Access-Control-Allow-Origin", "x-keyboard-layout", "x-opinion"]) {
    assert.ok(!cap.headerDenied(name), name);
  }
});

// #14496: src/pages_netcap_tests.rs `the_shared_name_table_gives_the_listed_answers` reads the same table.
test("the shared name table gives the listed answers", async () => {
  const table = JSON.parse(await readFile(new URL("../fixtures/capture_names.json", import.meta.url), "utf8"));
  const cap = worker().ctx.TrustyNetCapture, wrong = [];
  const check = (label, got, want) => { if (got !== want) wrong.push({label, got, want}); };
  for (const [name, parent, cls] of table.names) {
    const body = value => JSON.stringify(parent === null ? {[name]:value} : {[parent]:{[name]:value}});
    check(`json ${parent} ${name}`, cap.maskBody(body(12), "application/json").body, body(cls === "strong" ? "[REDACTED]" : 12));
    if (parent !== null) continue;
    check(`class ${name}`, cap.nameClass(name), cls);
    check(`header ${name}`, cap.headerDenied(name), cls === "strong");
    const url = value => `https://h.test/a?${encodeURIComponent(name)}=${value}`;
    check(`url ${name}`, cap.maskUrl(url("plain")), url(cls === "strong" ? "[REDACTED]" : "plain"));
  }
  for (const [body, want] of table.json) check("body", cap.maskBody(body, "application/json").body, want);
  for (const [url, want] of table.urls) check("url", cap.maskUrl(url), want);
  for (const [text, want] of table.text) check("text", cap.scrubText(text), want);
  assert.deepEqual(wrong, []);
});

test("R4: name/value pairs, [name, value] arrays and JSON inside strings are masked", () => {
  const cap = worker().ctx.TrustyNetCapture;
  const inner = JSON.stringify({auth:{password:"in-13580"}, rows:[1, 2]});
  const {body} = cap.maskBody(JSON.stringify({list:[{Name:"session", Value:"nv-13580"}, {field:"PIN", val:"fv-13580"},
    {label:"x-otp", data:"lv-13580"}, {k:"theme", v:"dark"}], pairs:[["password", "ar-13580"], ["lang", "en"]],
  cookies:[{key:"sid", content:"kv-13580"}], state:inner, note:"[not json"}), "application/json");
  assert.deepEqual(leaked(body, ["nv-13580", "fv-13580", "lv-13580", "ar-13580", "kv-13580", "in-13580"]), [], body);
  for (const kept of ['"v":"dark"', '["lang","en"]', '"note":"[not json"', '\\"rows\\":[1,2]']) assert.ok(body.includes(kept), body);
});

test("R5: a 2 MiB body is kept whole, crosses the 1 MiB frame in parts, and one over the cap is dropped whole", async () => {
  const fits = JSON.stringify({rows:"<a&b>".repeat(Math.floor((MIB2 - 64) / 5))});
  const over = JSON.stringify({rows:"y".repeat(MIB2)});
  const events = fire => {
    for (const id of ["big", "over"]) {
      fire({tabId:7}, "Network.requestWillBeSent", {requestId:id, timestamp:10, type:"XHR",
        request:{url:`https://api.example.test/v1/${id}`, method:"GET", headers:{}}});
      fire({tabId:7}, "Network.responseReceived", {requestId:id, type:"XHR",
        response:{status:200, statusText:"OK", mimeType:"application/json", headers:{}}});
      fire({tabId:7}, "Network.loadingFinished", {requestId:id, timestamp:10.1, encodedDataLength:10});
    }
  };
  const w = worker({events, bodies:{big:fits, over}});
  const started = (await w.capture({include_bodies:true, url_filter:"/v1/"})).result;
  assert.equal(started.entries, 2);
  assert.equal(started.truncated, true, "the over-cap body did not mark truncation");
  const got = [];
  let from = 0, offset = 0, text = "", parts = 0;
  while (from < started.entries) {
    const reply = await w.fetch(started.capture, from, "g-1", offset);
    // Chrome writes < > & as <-style escapes: six bytes each in the frame.
    const json = JSON.stringify(reply);
    const frame = new TextEncoder().encode(json).length + 5 * (json.match(/[<>&]/g)?.length ?? 0);
    assert.ok(frame < 1024 * 1024, `a ${frame}-byte frame`);
    const r = reply.result;
    if (r.part !== undefined) {
      text += r.part;
      parts += 1;
      if (r.part_end === r.part_total) { got.push(JSON.parse(text)); text = ""; offset = 0; } else offset = r.part_end;
    } else got.push(...r.entries);
    from = r.next;
  }
  assert.ok(parts > 1, "the 2 MiB entry was not sent in parts");
  const big = got.find(e => e.url.endsWith("/big")), dropped = got.find(e => e.url.endsWith("/over"));
  assert.equal(big.response_body, fits, "the 2 MiB body was changed");
  assert.equal(dropped.response_body, null);
  assert.equal(dropped.body_skipped, "too_large");
  assert.equal(dropped.body_truncated, true);
  // Masked first, then measured: a secret in an over-cap body never reaches a cut.
  const cap = w.ctx.TrustyNetCapture;
  assert.equal(cap.maskBody(JSON.stringify({token:"t", pad:"z".repeat(100)}), "application/json", 60).skipped, "too_large");
});

test("R6: a hotel payload, a GraphQL request and an ID-bearing URL keep every non-secret value", () => {
  const cap = worker().ctx.TrustyNetCapture;
  const hotel = '{"hotelIds":[101,102],"stayDate":"2026-12-20","currency":"USD","access":"public","code":"RACK","rooms":[{"id":"3f2b9c1e-8d4a-4f6b-9a2e-1c5d7e9f0a1b","rate":189.0}]}';
  assert.equal(cap.maskBody(hotel, "application/json").body, hotel);
  const gql = '{"operationName":"Rates","query":"query Rates($hotelId: ID!) { rates }","variables":{"hotelId":"H101","from":"2026-12-01","to":"2026-12-31","token":"T-SECRET"}}';
  const {body} = cap.maskBody(gql, "application/json");
  assert.equal(body, gql.replace('"T-SECRET"', '"[REDACTED]"'));
  const url = "https://pms.example.test/api/hotels/101/rates/3f2b9c1e-8d4a-4f6b-9a2e-1c5d7e9f0a1b?date=2026-12-20";
  assert.equal(cap.maskUrl(url), url);
  const sha = "https://h.test/commit/0123456789abcdef0123456789abcdef01234567/rooms;floor=3?page=2&sort=rate";
  assert.equal(cap.maskUrl(sha), sha);
  const {body: weak} = cap.maskBody(JSON.stringify({key:"read", code:"SplxlOBeZQQYbYS6WxSbIA", access:"Zx9-41aa/77"}),
    "application/json");
  assert.equal(weak, '{"key":"read","code":"[REDACTED]","access":"[REDACTED]"}');
});

test("R8: a value the JWT pass masked gains no stray bracket", () => {
  const cap = worker().ctx.TrustyNetCapture;
  assert.equal(cap.scrubText(`password=${JWT}`), "password=[REDACTED]");
  assert.equal(cap.scrubText("password=[REDACTED]&n=1"), "password=[REDACTED]&n=1");
  assert.equal(cap.scrubText("token:\nTV-13580"), "token:\n[REDACTED]");
});

// #13580 fix3: the live capture answered a bare BrowserDisconnected and the worker then stopped answering. Each
//   test below failed before the fix.
test("an unexpected exception in a read op names worker_exception and its site, never a bare BrowserDisconnected", async () => {
  const w = worker({reject:(target, method) => method === "Target.setAutoAttach" && !target.sessionId});
  const reply = await w.capture({});
  const text = JSON.stringify(reply);
  // #14034: the reply names the exception's class as a token, never its message.
  assert.deepEqual(reply, {id:"c1", ok:false, error:"BrowserDisconnected", tab:7, reason:"worker_exception",
    site:"netcapture.auto_attach", exception:"error"}, text);
  assert.ok(!text.includes("secret.example.test") && !text.includes(CANARY), text);
  // Any other read op's unexpected exception names the op; Chrome's text, which can carry a URL, never goes out.
  const other = plain(w.cmds.failure({id:"r1", op:"page_read"}, new Error(`no frame at https://x.test/${CANARY}`)));
  assert.deepEqual(other, {id:"r1", ok:false, error:"BrowserDisconnected", reason:"worker_exception", site:"page_read",
    exception:"error"});
});

// #14034: a worker_exception reply carries the exception class (a short token from a fixed list), never its
//   message, stack or any page data. Failed before the fix: no `exception` field.
test("a worker_exception reply names the exception class only", async () => {
  const w = worker({invalid:(target, method) => method === "Target.setAutoAttach" && !target.sessionId});
  const reply = await w.capture({});
  assert.equal(reply.site, "netcapture.auto_attach", JSON.stringify(reply));
  assert.equal(reply.exception, "type_error", JSON.stringify(reply));
  const read = err => plain(w.cmds.failure({id:"r1", op:"page_read"}, err)).exception;
  assert.equal(read(new RangeError(`at https://x.test/${CANARY}`)), "range_error");
  // A thrown non-Error, or an error whose name is not a standard class, is "other".
  assert.equal(read(`https://x.test/${CANARY}`), "other");
  assert.equal(read(Object.assign(new Error("x"), {name:`https://x.test/${CANARY}`})), "other");
});

// #14034: a request url_filter rejects, or one over the entry cap, is stored as null; `until:"idle"` (the default)
//   read `!e.done` on it and the capture failed as worker_exception at netcapture.record. Failed before the fix.
test("an idle capture with a request the url_filter rejects reaches idle and ends ok", async () => {
  const events = fire => {
    fire({tabId:7}, "Network.requestWillBeSent", {requestId:"k1", timestamp:10, type:"XHR",
      request:{url:"https://api.example.test/v1/plan", method:"GET", headers:{}}});
    fire({tabId:7}, "Network.requestWillBeSent", {requestId:"f1", timestamp:10.1, type:"Image",
      request:{url:"https://cdn.example.test/logo.png", method:"GET", headers:{}}});
    fire({tabId:7}, "Network.loadingFinished", {requestId:"k1", timestamp:10.2, encodedDataLength:10});
    fire({tabId:7}, "Network.loadingFinished", {requestId:"f1", timestamp:10.3, encodedDataLength:10});
  };
  const w = worker({events});
  const started = Date.now();
  const reply = await w.capture({until:"idle", url_filter:"/v1/", window_ms:5000});
  assert.equal(reply.ok, true, JSON.stringify(reply));
  assert.equal(reply.result.entries, 1);
  assert.ok(Date.now() - started < 4000, "the capture ran to its window instead of ending at idle");
  assert.deepEqual((await drain(w, reply.result)).map(e => e.url), ["https://api.example.test/v1/plan"]);
});

test("an idle capture past the entry cap reaches idle and ends ok", async () => {
  const many = fire => {
    for (let i = 0; i < 2001; i++) {
      fire({tabId:7}, "Network.requestWillBeSent", {requestId:`m${i}`, timestamp:10, type:"XHR",
        request:{url:`https://api.example.test/v1/m/${i}`, method:"GET", headers:{}}});
      fire({tabId:7}, "Network.loadingFinished", {requestId:`m${i}`, timestamp:10.1, encodedDataLength:1});
    }
  };
  const w = worker({events:many});
  const reply = await w.capture({until:"idle", window_ms:5000});
  assert.equal(reply.ok, true, JSON.stringify(reply));
  assert.equal(reply.result.entries, 2000);
  assert.equal(reply.result.truncated, true);
  await w.ctx.TrustyNetCapture.cancelAll(); // frees the unfetched buffer and its timer
});

test("a teardown command Chrome throws on synchronously still ends the tab's turn and removes the listeners", async () => {
  const w = worker({invalid:(target, method) => target.sessionId === "S1" && method === "Network.disable"});
  const reply = await w.capture({});
  assert.equal(reply.ok, true, JSON.stringify(reply));
  assert.equal(w.calls.filter(([k]) => k === "detach").length, 1, "the turn was never released");
  assert.equal(w.listeners.event.size + w.listeners.detach.size, 0);
  // The tab's next capture takes its turn at once instead of waiting out a turn that never ends.
  const started = Date.now();
  const again = await w.capture({});
  assert.equal(again.ok, true, JSON.stringify(again));
  assert.ok(Date.now() - started < 1500, `the next capture waited ${Date.now() - started} ms for the turn`);
  await w.ctx.TrustyNetCapture.cancelAll(); // frees the unfetched buffers and their timers
});

test("the detach watch is removed once no capture runs, after a refusal too", async () => {
  const w = worker();
  const original = w.chrome.debugger.detach;
  assert.equal((await w.capture({})).ok, true);
  assert.equal(w.chrome.debugger.detach, original, "the detach wrapper outlived the capture");
  const busy = worker({busy:true});
  const before = busy.chrome.debugger.detach;
  assert.equal((await busy.capture({})).error, "DebuggerBusy");
  assert.equal(busy.chrome.debugger.detach, before, "the detach wrapper outlived a refused claim");
  await w.ctx.TrustyNetCapture.cancelAll();
});

// #14546: a reload that would send a form again, or drop input the page guards, is refused; nothing is left behind.
// `kept` is 1 where emulation.js listens for detaches: it keeps that one listener for good.
const released = (w, name, kept = 0) => {
  assert.equal(w.calls.filter(([k]) => k === "detach").length, 1, name);
  assert.equal(w.listeners.event.size + w.listeners.detach.size, kept, name);
  assert.deepEqual([w.net.fetch, w.net.bypass, w.net.dialog, w.net.waiting], [false, false, false, null], name);
  assert.deepEqual(w.net.left, [[false, false]], `${name}: the hold or the bypass was on at the detach`);
};
test("a reload of a form result is refused and sends nothing", async () => {
  const w = worker({events:() => {}, reload:{method:"POST"}});
  const reply = await w.capture({reload:true, window_ms:300});
  if (reply.ok) await drain(w, reply.result); // frees the buffer's timer when the reload went through
  assert.deepEqual(w.net.served, [], "the form was sent again");
  assert.deepEqual([reply.error, reply.cause, reply.tab], ["ReloadRefused", "form_result", 7], JSON.stringify(reply));
  assert.ok(reply.next.includes("page_navigate"), reply.next);
  assert.equal(w.net.bypassed, true, "a service worker could have sent it");
  released(w);
});

test("a reload of a GET page is recorded from its first request", async () => {
  for (const until of ["window", "navigation"]) {
    const w = worker({events:() => {}, reload:{method:"GET"}});
    const started = Date.now();
    const reply = await w.capture({reload:true, until, window_ms:until === "window" ? 300 : 4000});
    assert.equal(reply.ok, true, JSON.stringify(reply));
    if (until === "navigation") assert.ok(Date.now() - started < 3000, "the load did not end the capture");
    const [first] = await drain(w, reply.result);
    assert.deepEqual([first.resource_type, first.method, first.status], ["Document", "GET", 200], until);
    assert.deepEqual(w.net.served, ["GET"], until);
    released(w, until);
  }
});

test("a reload the page asks about is refused and its dialog is closed", async () => {
  const w = worker({events:() => {}, reload:{method:"GET", dialog:true}});
  const reply = await w.capture({reload:true, window_ms:300});
  assert.deepEqual([reply.error, reply.cause], ["ReloadRefused", "unsaved_input"], JSON.stringify(reply));
  assert.deepEqual(w.cdp("Page.handleJavaScriptDialog").map(([, , , p]) => p.accept), [false]);
  released(w);
});

test("a reload whose request cannot be checked is refused as unconfirmed", async () => {
  for (const method of ["Page.getFrameTree", "Network.setBypassServiceWorker", "Fetch.enable"]) {
    const w = worker({events:() => {}, reload:{method:"GET"}, reject:(_, m) => m === method});
    const reply = await w.capture({reload:true, window_ms:300});
    assert.deepEqual([reply.error, reply.cause], ["ReloadRefused", "unconfirmed"], method);
    assert.equal(w.cdp("Page.reload").length, 0, `reloaded without ${method}`);
  }
  const silent = worker({events:() => {}, reload:{silent:true}});
  const reply = await silent.capture({reload:true, window_ms:300});
  assert.deepEqual([reply.error, reply.cause], ["ReloadRefused", "unconfirmed"], JSON.stringify(reply));
  assert.equal(silent.cdp("Page.stopLoading").length, 1);
  released(silent);
});

test("a capture stopped while its reload is on the way sends no request", async () => {
  for (const method of ["GET", "POST"]) {
    const w = worker({events:() => {}, reload:{method, delay:200}});
    const pending = w.capture({reload:true, window_ms:60000});
    for (let i = 0; i < 100 && w.cdp("Page.reload").length === 0; i++) await new Promise(done => setTimeout(done, 5));
    await w.ctx.TrustyNetCapture.cancelGrant("g-1");
    assert.equal((await pending).reason, "capture_cancelled", method);
    await new Promise(done => setTimeout(done, 300)); // past the moment the reload would reach the server
    assert.deepEqual(w.net.served, [], method);
    released(w, method);
  }
});

// #14546: the arms in which something else happens while the reload is on its way. A held emulation makes the capture
//   share its attachment, as in a grant's work.
const emulate = async w => {
  const reply = await w.send({id:"e1", op:"page_emulate", email, grant:"g-1", tab:7, javascript:true,
    color_scheme:"dark", width:0, height:0});
  assert.equal(reply.ok, true, JSON.stringify(reply));
};
const until = async (what, ready) => {
  for (let i = 0; i < 400 && !ready(); i++) await new Promise(done => setTimeout(done, 5));
  assert.ok(ready(), what);
};
const order = w => w.calls.map(([k, m]) => k === "detach" ? "detach" : m);
// A worker whose captures and buffers end with the test, so a failed one does not keep the run open.
const guarded = (t, options) => {
  const w = worker(options);
  t.after(() => w.ctx.TrustyNetCapture.cancelAll());
  return w;
};

test("our own detach during a reload stops the load first", async t => {
  const w = guarded(t, {events:() => {}, reload:{method:"POST", delay:150}});
  await emulate(w);
  const pending = w.capture({reload:true, window_ms:60000});
  await until("no reload", () => w.cdp("Page.reload").length === 1);
  const ended = await w.send({id:"x1", op:"grant_end", email, grant:"g-1", reason:"revoked", last:true});
  assert.equal(ended.ok, true, JSON.stringify(ended));
  assert.equal((await pending).reason, "debugger_lost");
  await new Promise(done => setTimeout(done, 300)); // past the moment the reload would reach the server
  assert.deepEqual(w.net.served, [], "the form was sent again");
  const steps = order(w).filter(m => ["Page.reload", "Page.stopLoading", "detach"].includes(m));
  assert.deepEqual(steps, ["Page.reload", "Page.stopLoading", "detach"]);
  assert.equal(w.listeners.event.size + w.listeners.detach.size, 1);
  // A detach that comes before the reload leaves nothing to judge it with, so the reload is not sent.
  let answer;
  const early = guarded(t, {events:() => {}, reload:{method:"POST"}, slow:{"Fetch.enable":new Promise(done => { answer = done; })}});
  await emulate(early);
  const waiting = early.capture({reload:true, window_ms:60000});
  await until("not armed", () => early.cdp("Fetch.enable").length === 1);
  await early.ctx.TrustyEmulation.resetGrant("g-1");
  answer();
  assert.equal((await waiting).reason, "debugger_lost");
  assert.equal(early.cdp("Page.reload").length, 0, "a reload went out after the detach");
});

test("another request of the page is no proof that a reload is safe", async t => {
  const page = "https://app.example.test/x", other = "https://app.example.test/other";
  const go = async (method, first) => {
    const w = guarded(t, {events:() => {}, reload:{method, first}});
    const reply = await w.capture({reload:true, window_ms:300});
    if (reply.ok) await drain(w, reply.result);
    return {w, reply};
  };
  // The page's own GET, to another address or to its own, comes first; the reload's POST follows.
  for (const url of [other, page]) {
    const {w, reply} = await go("POST", [{method:"GET", url}]);
    assert.deepEqual(w.net.served, ["GET"], `the form was sent again after a GET of ${url}`);
    assert.deepEqual([reply.error, reply.cause], ["ReloadRefused", "form_result"], JSON.stringify(reply));
    released(w, url);
  }
  // The page's own GET and no request of the reload: nothing is proven.
  const alone = await go(null, [{method:"GET", url:page}]);
  assert.deepEqual([alone.reply.error, alone.reply.cause], ["ReloadRefused", "unconfirmed"], JSON.stringify(alone.reply));
  released(alone.w);
  // A form the page sends itself does not go on while requests are held.
  const own = await go("GET", [{method:"POST", url:other}]);
  assert.deepEqual(own.w.net.served, [], "a form went out while requests were held");
  assert.deepEqual([own.reply.error, own.reply.cause], ["ReloadRefused", "unconfirmed"], JSON.stringify(own.reply));
  released(own.w);
  // The page's own GET, then a reload that is a GET: recorded.
  const fine = await go("GET", [{method:"GET", url:other}]);
  assert.equal(fine.reply.ok, true, JSON.stringify(fine.reply));
  assert.deepEqual(fine.w.net.served, ["GET", "GET"]);
  released(fine.w);
});

test("header rules that end during a reload leave the bypass on until it is judged", async t => {
  const w = guarded(t, {events:() => {}, reload:{method:"GET", delay:200}});
  await w.ctx.TrustyEmulation.holdForHeaders(7);
  assert.equal(w.net.bypass, true);
  const pending = w.capture({reload:true, window_ms:500});
  await until("no reload", () => w.cdp("Page.reload").length === 1);
  const gone = w.ctx.TrustyEmulation.releaseHeaders(7);
  await new Promise(done => setTimeout(done, 100));
  assert.deepEqual(w.net.served, []);
  assert.equal(w.net.bypass, true, "the bypass ended while the reload was on its way");
  const reply = await pending;
  assert.equal(reply.ok, true, JSON.stringify(reply));
  await drain(w, reply.result);
  await gone;
  released(w, "headers", 1);
  // Without a capture the bypass ends with the rules, also where an emulation keeps the attachment.
  const kept = guarded(t, {events:() => {}});
  await emulate(kept);
  await kept.ctx.TrustyEmulation.holdForHeaders(7);
  await kept.ctx.TrustyEmulation.releaseHeaders(7);
  assert.deepEqual([kept.net.bypass, kept.net.left], [false, []]);
});

test("a hold Chrome confirms too late is taken back", {timeout:30000}, async t => {
  for (const method of ["Page.getFrameTree", "Network.setBypassServiceWorker", "Fetch.enable"]) {
    let answer;
    const slow = {[method]:new Promise(done => { answer = done; })};
    // Only the wait for the arming is cut short.
    const w = guarded(t, {events:() => {}, reload:{method:"GET"}, slow,
      timeout:(fn, ms, ...rest) => setTimeout(fn, ms === 5000 || ms === 1000 ? 50 : ms, ...rest)});
    await emulate(w);
    const reply = await w.capture({reload:true, window_ms:300});
    assert.deepEqual([reply.error, reply.cause], ["ReloadRefused", "unconfirmed"], method);
    answer();
    await new Promise(done => setTimeout(done, 50));
    assert.deepEqual([w.net.fetch, w.net.bypass], [false, false], `${method}: left on`);
    assert.equal(w.cdp("Page.reload").length, 0, method);
    assert.equal(w.listeners.event.size + w.listeners.detach.size, 1, method);
    assert.deepEqual(w.net.left, [], "the emulation lost its attachment");
  }
  // A newer capture of the tab holds its own reload; the late answer does not end that hold.
  let answer, turn = 0;
  const w = guarded(t, {events:() => {}, reload:{method:"POST", delay:150},
    slow:{get "Fetch.enable"() { return turn++ === 0 ? new Promise(done => { answer = done; }) : null; }},
    timeout:(fn, ms, ...rest) => setTimeout(fn, ms === 5000 && turn === 1 ? 50 : ms, ...rest)});
  await emulate(w);
  const first = w.capture({reload:true, window_ms:300});
  await until("not armed", () => turn === 1);
  assert.equal((await first).cause, "unconfirmed");
  const second = w.capture({reload:true, window_ms:300});
  await until("no reload", () => w.cdp("Page.reload").length === 1);
  answer();
  const reply = await second;
  if (reply.ok) await drain(w, reply.result);
  assert.deepEqual(w.net.served, [], "the late answer let the newer reload's form go");
  assert.equal(reply.cause, "form_result", JSON.stringify(reply));
  assert.deepEqual([w.net.fetch, w.net.bypass], [false, false]);
});

test("what starts while header rules end keeps Network, its bypass and its debugger", {timeout:30000}, async t => {
  const wrong = [];
  for (const emulated of [true, false]) {
    for (const wait of [0, 2, 6, 10]) {
      const name = `${wait} ms after the rules end, ${emulated ? "with" : "without"} emulation`;
      const start = async () => {
        const w = guarded(t, {events:() => {}, reload:{method:"GET", delay:20}, lag:4});
        if (emulated) await emulate(w);
        await w.ctx.TrustyEmulation.holdForHeaders(7);
        assert.deepEqual([w.net.network, w.net.bypass], [true, true], name);
        const gone = w.ctx.TrustyEmulation.releaseHeaders(7);
        if (wait > 0) await new Promise(done => setTimeout(done, wait));
        return {w, gone};
      };
      const {w, gone} = await start();
      const reply = await w.capture({reload:true, window_ms:200});
      await gone;
      if (reply.ok) await drain(w, reply.result);
      if (!reply.ok || w.net.sound.join() !== "true") wrong.push([name, "capture", reply.error ?? "ok", reply.reason ?? null, w.net.sound]);
      // Nobody needs them any more: all is off, and only the emulation keeps its attachment.
      const rest = [w.net.fetch, w.net.network, w.net.bypass, w.net.attached];
      if (rest.join() !== [false, false, false, emulated].join()) wrong.push([name, "left after the capture", rest]);
      // New rules of the tab in the same moment stand, with their bypass.
      const again = await start();
      await again.w.ctx.TrustyEmulation.holdForHeaders(7);
      await again.gone;
      const kept = [again.w.net.network, again.w.net.bypass, again.w.net.attached, again.w.ctx.TrustyEmulation.headers(7)];
      if (kept.includes(false)) wrong.push([name, "new rules", kept]);
    }
  }
  assert.deepEqual(plain(wrong), []);
});
