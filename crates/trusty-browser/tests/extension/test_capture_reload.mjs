// #14546: page_capture_network with reload=true in real Chromium, on pages reached by POST and by GET.
// Why: only Chromium shows whether a reload sends a form again, and whether it leaves a dialog open.
// What: a loopback server lists every request it receives. Each case reaches its page in a background tab, runs the
//   capture through TrustyPages.commands as the native port drives it, and compares the POSTs before and after.
//   It also checks that the debugger is off the tab and that the page still answers, so no dialog is open.
// Run: node --test crates/trusty-browser/tests/extension/test_capture_reload.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {OPEN, withChromium} from "./lib/chromium.mjs";

const form = (id, action, target = "") =>
  `<form id="${id}" method="post" action="${action}" ${target}><input name="item" value="1"><button>Send</button></form>`;
const PAGES = {
  "/":"<p>Start</p>" + form("direct", "/done") + form("seeother", "/see-other") + form("kept", "/keep-method") +
    form("worker", "/sw/done"),
  "/child":`<p>Parent</p><iframe name="inner" src="/blank"></iframe>` + form("inner", "/inner-done", 'target="inner"'),
  "/load":`<p>Load</p><script>fetch("/data")</script>`,
  "/unsaved":`<p>Unsaved</p><script>addEventListener("beforeunload", e => { e.preventDefault(); e.returnValue = "x"; });</script>`,
  "/again":`<p>Again</p><script>if (!sessionStorage.n || performance.getEntriesByType("navigation")[0].type === "reload") {
    sessionStorage.n = 1; location.replace(location.href); }</script>`,
  // Sends its form only when it is reloaded, so the page to capture is this one.
  "/relay-armed":form("relay", "/relayed") + `<script>
    if (performance.getEntriesByType("navigation")[0].type === "reload") document.getElementById("relay").submit();</script>`,
  "/sw/":`<p>Worker</p>` + form("send", "/sw/done") + `<script>
    navigator.serviceWorker.register("/sw/sw.js").then(() => navigator.serviceWorker.ready)
      .then(() => { document.title = "ready"; });</script>`,
};

// The server and what it received, as "METHOD /path".
function site() {
  const seen = [];
  const serve = (req, res) => {
    const {pathname} = new URL(req.url, "http://127.0.0.1");
    seen.push(`${req.method} ${pathname}`);
    req.resume();
    const send = (status, type, body, more = {}) => { res.writeHead(status, {"Content-Type":type, ...more}); res.end(body); };
    if (pathname === "/see-other") return send(303, "text/plain", "", {Location:"/after"});
    if (pathname === "/moved") return send(302, "text/plain", "", {Location:"/after"});
    if (pathname === "/keep-method") return send(307, "text/plain", "", {Location:"/done"});
    if (pathname === "/data") return send(200, "application/json", `{"rows":[1]}`);
    if (pathname === "/sw/sw.js") {
      return send(200, "text/javascript", `addEventListener("fetch", e => e.respondWith(fetch(e.request)));`);
    }
    return send(200, "text/html; charset=utf-8", PAGES[pathname] ?? `<p>${req.method} ${pathname}</p>`);
  };
  return {serve, seen, posts:() => seen.filter(s => s.startsWith("POST "))};
}

// Submits the form `id` and waits until the tab, or its child frame, shows `path`.
const SUBMIT = `async ({tab, id, path, frame = false}) => {
  await chrome.scripting.executeScript({target:{tabId:tab}, args:[id],
    func:id => { setTimeout(() => document.getElementById(id).requestSubmit(), 0); }});
  for (let i = 0; i < 100; i++) {
    await new Promise(done => setTimeout(done, 100));
    const found = await chrome.scripting.executeScript({target:{tabId:tab, allFrames:true},
      func:() => [location.pathname, document.readyState]}).catch(() => []);
    if (found.some(f => (f.frameId !== 0) === frame && f.result?.[0] === path && f.result[1] === "complete")) return true;
  }
  throw new Error("the form's result never loaded");
}`;

// Marks the page as touched by the user, which Chrome's leave dialog and its Back both require.
const TOUCH = `async tabId => {
  await chrome.debugger.attach({tabId}, "1.3");
  await chrome.debugger.sendCommand({tabId}, "Runtime.evaluate", {expression:"1", userGesture:true});
  await chrome.debugger.detach({tabId});
}`;

// One capture with reload=true; then its entries, whether the debugger is on the tab, whether the page answers
// within 3 s (an open dialog holds it) and whether it is still the same document.
const CAPTURE = `async ({tab, until = "window"}) => {
  const look = () => chrome.scripting.executeScript({target:{tabId:tab, frameIds:[0]}, func:() => location.pathname});
  const [before] = await look();
  const base = {email:"qa@example.org", grant:"g", tab};
  const send = async ask => {
    try { return await __qa.command(ask); } catch (error) { return __qa.failure(ask, error); }
  };
  const started = Date.now();
  const reply = await send({...base, id:"c", op:"page_capture_network", document:before.documentId, window_ms:3000,
    until, include_bodies:false, url_filter:null, max_body_bytes:2097152, reload:true});
  const took = Date.now() - started, entries = [];
  while (reply.ok && entries.length < reply.result.entries) {
    const more = await send({...base, id:"f", op:"page_capture_fetch", capture:reply.result.capture,
      from:entries.length, offset:0});
    if (!more.ok || more.result.entries.length === 0) throw new Error(JSON.stringify(more));
    entries.push(...more.result.entries);
  }
  const attached = (await chrome.debugger.getTargets()).some(t => t.tabId === tab && t.attached);
  const after = await Promise.race([look().then(([f]) => f, () => null),
    new Promise(done => setTimeout(() => done(null), 3000))]);
  return {reply, took, attached, answers:after !== null, path:after?.result ?? null,
    same:after?.documentId === before.documentId,
    entries:entries.map(e => [e.method, new URL(e.url).pathname, e.resource_type, e.status])};
}`;

function settled(seen) {
  assert.equal(seen.answers, true, "the page does not answer: a dialog may be open. " + JSON.stringify(seen));
  assert.equal(seen.attached, false, "the debugger stayed attached");
}
function refused(seen, cause) {
  assert.deepEqual([seen.reply.error, seen.reply.cause], ["ReloadRefused", cause], JSON.stringify(seen.reply));
  assert.equal(seen.same, true, "the refused reload changed the page");
  settled(seen);
}

test("control: the server counts each submitted form once and no GET", {timeout:120000}, t => {
  const {serve, posts} = site();
  return withChromium(t, null, async ({run, url}) => {
    for (const n of [1, 2]) {
      const {tab} = await run(OPEN, url);
      assert.equal(posts().length, n - 1, "a GET counted as a POST");
      await run(SUBMIT, {tab, id:"direct", path:"/done"});
      assert.deepEqual(posts(), Array(n).fill("POST /done"));
    }
  }, {serve});
});

test("a capture with reload=true never sends a submitted form again", {timeout:120000}, t => {
  const {serve, posts} = site();
  return withChromium(t, null, async ({run, url}) => {
    const {tab} = await run(OPEN, url);
    await run(SUBMIT, {tab, id:"direct", path:"/done"});
    assert.deepEqual(posts(), ["POST /done"], "the form was not sent once before the capture");
    const seen = await run(CAPTURE, {tab});
    t.diagnostic(JSON.stringify(seen));
    assert.deepEqual(posts(), ["POST /done"], "the reload sent the form again");
    refused(seen, "form_result");
  }, {serve});
});

// Each case answers a tab whose page Chrome would reload with a POST.
const FORMS = {
  "a 307 that keeps the POST":async (run, url) => {
    const {tab} = await run(OPEN, url);
    await run(SUBMIT, {tab, id:"kept", path:"/done"});
    return tab;
  },
  "a form result reached again by Back":async (run, url) => {
    const {tab} = await run(OPEN, url);
    await run(SUBMIT, {tab, id:"direct", path:"/done"});
    await run(TOUCH, tab); // Chrome's Back skips a page the user never touched.
    await run(`async ({tab, url}) => {
      const at = async path => {
        for (let i = 0; i < 100; i++) {
          const t = await chrome.tabs.get(tab);
          if (t.status === "complete" && new URL(t.url).pathname === path) return;
          await new Promise(done => setTimeout(done, 100));
        }
        throw new Error("never reached " + path);
      };
      await chrome.tabs.update(tab, {url:url + "other"});
      await at("/other");
      await chrome.tabs.goBack(tab);
      await at("/done");
      await new Promise(done => setTimeout(done, 500));
    }`, {tab, url});
    return tab;
  },
  "a form result behind a fragment":async (run, url) => {
    const {tab} = await run(OPEN, url);
    await run(SUBMIT, {tab, id:"direct", path:"/done"});
    await run(`async tab => { await chrome.scripting.executeScript({target:{tabId:tab}, func:() => { location.hash = "part"; }});
      await new Promise(done => setTimeout(done, 500)); }`, tab);
    return tab;
  },
  "a form result a service worker fetched":async (run, url) => {
    const {tab} = await run(OPEN, url + "sw/");
    await run(`async tab => {
      for (let i = 0; i < 100 && (await chrome.tabs.get(tab)).title !== "ready"; i++) await new Promise(done => setTimeout(done, 100));
      if ((await chrome.tabs.get(tab)).title !== "ready") throw new Error("the page's service worker never started");
    }`, tab);
    await run(SUBMIT, {tab, id:"send", path:"/sw/done"});
    return tab;
  },
};
for (const [name, reach] of Object.entries(FORMS)) {
  test(`a capture with reload=true refuses ${name}`, {timeout:120000}, t => {
    const {serve, posts} = site();
    return withChromium(t, null, async ({run, url}) => {
      const tab = await reach(run, url), before = posts();
      assert.ok(before.length > 0, "no form was sent");
      const seen = await run(CAPTURE, {tab});
      t.diagnostic(JSON.stringify(seen));
      assert.deepEqual(posts(), before, "the reload sent the form again");
      refused(seen, "form_result");
    }, {serve});
  });
}

test("a capture with reload=true records a GET page from its first request", {timeout:120000}, t => {
  const {serve, seen:requests, posts} = site();
  return withChromium(t, null, async ({run, url}) => {
    // A page opened by its address, for each `until` that waits for the load.
    for (const until of ["window", "navigation", "idle"]) {
      const {tab} = await run(OPEN, url + "load"), from = requests.length;
      const seen = await run(CAPTURE, {tab, until});
      assert.equal(seen.reply.ok, true, JSON.stringify(seen.reply));
      assert.deepEqual(seen.entries[0], ["GET", "/load", "Document", 200], JSON.stringify(seen.entries));
      assert.ok(seen.entries.some(([, path]) => path === "/data") || until === "navigation", JSON.stringify(seen.entries));
      assert.equal(requests.slice(from).filter(r => r === "GET /load").length, 1, "the page was not loaded once");
      if (until !== "window") assert.ok(seen.took < 3000, `${until} waited for the window`);
      settled(seen);
    }
    // A redirect after the form leaves a GET page, which reloads.
    const {tab} = await run(OPEN, url);
    await run(SUBMIT, {tab, id:"seeother", path:"/after"});
    const after = await run(CAPTURE, {tab});
    assert.equal(after.reply.ok, true, JSON.stringify(after.reply));
    assert.deepEqual(after.entries[0], ["GET", "/after", "Document", 200], JSON.stringify(after.entries));
    assert.deepEqual(posts(), ["POST /see-other"], "the reload sent the form again");
    settled(after);
    // A form inside a child frame: the parent reloads and the child starts at its `src`.
    const parent = await run(OPEN, url + "child");
    await run(SUBMIT, {tab:parent.tab, id:"inner", path:"/inner-done", frame:true});
    const child = await run(CAPTURE, {tab:parent.tab});
    t.diagnostic(JSON.stringify(child));
    assert.deepEqual(posts(), ["POST /see-other", "POST /inner-done"], "the reload sent the child frame's form again");
    assert.equal(child.reply.ok, true, JSON.stringify(child.reply));
    settled(child);
  }, {serve});
});

test("a capture with reload=true closes the page's leave dialog and keeps the page", {timeout:120000}, t => {
  const {serve, seen:requests} = site();
  return withChromium(t, null, async ({run, url}) => {
    const {tab} = await run(OPEN, url + "unsaved");
    // Chrome asks only on a page the user has touched.
    await run(TOUCH, tab);
    const from = requests.length, seen = await run(CAPTURE, {tab});
    t.diagnostic(JSON.stringify(seen));
    refused(seen, "unsaved_input");
    assert.equal(requests.slice(from).filter(r => r === "GET /unsaved").length, 0, "the page was loaded again");
  }, {serve});
});

// The command is sent, then this extension detaches the tab in the same step, before Chrome can show the request.
test("a detach of our own right after the reload never sends a submitted form again", {timeout:120000}, t => {
  const {serve, posts} = site();
  return withChromium(t, null, async ({run, url}) => {
    const {tab} = await run(OPEN, url);
    await run(SUBMIT, {tab, id:"direct", path:"/done"});
    await run(`async tab => {
      const send = chrome.debugger.sendCommand;
      globalThis.__left = 0;
      chrome.debugger.sendCommand = function (target, method, ...rest) {
        const reply = send.call(this, target, method, ...rest);
        if (method === "Page.reload") { __left += 1; void chrome.debugger.detach({tabId:tab}).catch(() => {}); }
        return reply;
      };
    }`, tab);
    const seen = await run(CAPTURE, {tab});
    t.diagnostic(JSON.stringify(seen));
    assert.equal(await run("async () => __left"), 1, "the tab was not detached during the reload");
    assert.deepEqual(posts(), ["POST /done"], "the reload sent the form again");
    assert.equal(seen.reply.reason, "debugger_lost", JSON.stringify(seen.reply));
    assert.equal(seen.same, true, "the page changed");
    settled(seen);
  }, {serve});
});

test("a capture with reload=true loads a page that changed its own address or sends a form as it loads", {timeout:120000}, t => {
  const {serve, seen:requests, posts} = site();
  return withChromium(t, null, async ({run, url}) => {
    // A form result that gave itself another address reloads that address with a GET.
    const {tab} = await run(OPEN, url);
    await run(SUBMIT, {tab, id:"direct", path:"/done"});
    await run(`async tab => { await chrome.scripting.executeScript({target:{tabId:tab},
      func:() => { history.pushState(null, "", "/pushed"); }}); await new Promise(done => setTimeout(done, 500)); }`, tab);
    const pushed = await run(CAPTURE, {tab});
    t.diagnostic(JSON.stringify(pushed));
    assert.equal(pushed.reply.ok, true, JSON.stringify(pushed.reply));
    assert.deepEqual(pushed.entries[0], ["GET", "/pushed", "Document", 200], JSON.stringify(pushed.entries));
    assert.deepEqual(posts(), ["POST /done"]);
    settled(pushed);
    // A GET redirect, and a page that goes to its own address once.
    for (const path of ["/moved", "/again"]) {
      const opened = await run(OPEN, url + path.slice(1));
      const got = await run(CAPTURE, {tab:opened.tab});
      t.diagnostic(JSON.stringify(got));
      assert.equal(got.reply.ok, true, JSON.stringify(got.reply));
      assert.deepEqual(got.entries[0].slice(0, 3), ["GET", path === "/moved" ? "/after" : path, "Document"]);
      settled(got);
    }
    // A page that sends a form by itself while it loads, as a sign-in relay does, still does so.
    const relay = await run(OPEN, url + "relay"), from = requests.length;
    await run(`async ({tab, url}) => { await chrome.tabs.update(tab, {url:url + "relay-armed"});
      await new Promise(done => setTimeout(done, 1500)); }`, {tab:relay.tab, url});
    const sent = await run(CAPTURE, {tab:relay.tab});
    t.diagnostic(JSON.stringify([sent, requests.slice(from)]));
    assert.equal(sent.reply.ok, true, JSON.stringify(sent.reply));
    assert.equal(requests.slice(from).filter(r => r === "POST /relayed").length, 1, "the page's own form was held back");
    settled(sent);
  }, {serve});
});
