// #12983: how long a stopped capture keeps the tab's debugger turn when Chrome answers none of its commands.
// Why: the tab's next command waits 2 s for its turn and is then refused DebuggerBusy.
// What: the shipped worker over the fake Chrome of fixture.mjs, with a fake clock whose timers fire one at a time, each
//   at its moment, so a held time is the exact sum of the waits. From one command on, Chrome carries every command out
//   in its order and answers none until the test ends the silence.
// Run: node --test crates/trusty-browser/tests/js/netcapture_stop.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {codeFixture, connectGrant, seedRow, settle} from "./fixture.mjs";

const ID = "jabfhcolknbbdajilgpficniedhcfahc";
const LIMIT = 2000; // emulation.js TURN_WAIT
const FREE = 800; // netcapture.js STOP_WAIT: with the 1000 ms a header release may take after it, still below LIMIT.
const HOLDER = 1900; // How long after the stop the user before a waiting capture ends.
const CAPTURE = {document:"doc-7", window_ms:60000, until:"window", include_bodies:false, url_filter:null,
  max_body_bytes:1000, reload:false};
const EMULATE = {javascript:false, color_scheme:"dark", width:0, height:0};

async function ready(options) {
  const f = await codeFixture(options), {grant} = await connectGrant(f), other = seedRow(f, "g-other");
  // `form`: a submitted form the reload would send again, on its way or held. Only Page.stopLoading drops it;
  //   Fetch.disable and a detach let it go to the server.
  // `log` and `attached` are tab 7's; `held` are the attached tabs. `fails` is a command Chrome rejects.
  const page = {held:new Set(), silentFrom:null, silent:false, form:false, sent:0, log:[], unanswered:[], outcomes:[],
    fails:null, capturing:false, attachHangs:false, get attached() { return this.held.has(7); }};
  const letGo = () => { if (page.form) page.sent += 1; page.form = false; };
  const base = Date.now();
  f.ctx.Date = class extends Date { static now() { return base + f.clock.now; } };
  f.clock.manual = true;
  const wait = method => {
    page.silent ||= method === page.silentFrom;
    return page.silent ? new Promise(done => page.unanswered.push(done)) : null;
  };
  Object.assign(f.chrome.debugger, {
    onDetach:{addListener() {}, removeListener() {}},
    attach:async ({tabId}) => {
      if (tabId === 7) page.log.push("attach");
      if (page.held.has(tabId)) throw new Error("Another debugger is already attached to the tab with id: 7.");
      await wait("attach");
      // Only the capture's own attach; the next command's comes once the capture has ended.
      if (page.attachHangs && page.outcomes.length === 0) await new Promise(done => page.unanswered.push(done));
      page.held.add(tabId);
    },
    detach:async ({tabId}) => {
      if (tabId === 7) page.log.push("detach");
      if (!page.held.has(tabId)) throw new Error("Debugger is not attached to the tab with id: 7.");
      page.held.delete(tabId);
      if (tabId === 7) letGo();
    },
    sendCommand:async ({tabId, sessionId}, method) => {
      if (!page.held.has(tabId)) throw new Error("Debugger is not attached to the tab with id: 7.");
      if (tabId === 7) page.log.push(sessionId ? `${sessionId} ${method}` : method);
      if (method === "Page.reload") page.form = true;
      if (method === page.fails) throw new Error("Internal error");
      if (method === "Page.stopLoading") page.form = false;
      if (method === "Fetch.disable") letGo();
      await wait(method);
      return method === "Page.getFrameTree" ? {frameTree:{frame:{id:"F1"}}} : {};
    },
  });
  const capture = f.ctx.TrustyNetCapture.capture;
  f.ctx.TrustyNetCapture.capture = (...args) => {
    page.capturing = true;
    const work = capture(...args);
    work.then(() => page.outcomes.push("ok"), error => page.outcomes.push(error.fields?.reason ?? error.message));
    return work;
  };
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
  return {f, grant, other, page, pass};
}

const STOPS = {
  "Cancel":({f}) => f.chrome.runtime.onMessage.fire({type:"trusty-cancel", x:1, y:1}, {id:ID, frameId:0, tab:{id:7}}, () => {}),
  "the end of the grant":({f, grant}) => { void f.command("grant_end", {grant, reason:"revoked", last:false}); },
  "a lost link":({f}) => { f.native.onDisconnect.fire(); },
};
// Phase -> the command from which on Chrome is silent, what the capture asks, and how long it goes on before the stop.
const reload = {reload:true}, PHASES = {
  "its first look at the page":[null, {probing:true}],
  "waiting for its turn":[null, {waiting:true}],
  "attaching":["attach", {}],
  "Network.enable":["Network.enable", {}],
  "Page.enable":["Page.enable", reload],
  "Target.setAutoAttach":["Target.setAutoAttach", reload],
  "preparing the reload, Page.getFrameTree":["Page.getFrameTree", reload],
  "preparing the reload, the bypass":["Network.setBypassServiceWorker", reload],
  "preparing the reload, Fetch.enable":["Fetch.enable", reload],
  "reload sent":["Page.reload", reload],
  "reload sent, 3 s ago":["Page.reload", reload, 3000],
  "recording":[null, {}, 1050],
  "recording a child frame":[null, {child:true}, 1050],
  "reading response bodies":[null, {bodies:true, window_ms:1000, include_bodies:true, url_filter:"/data"}, 1050],
  "its own teardown":[null, {window_ms:1000}, 1500],
};
const HOLDS = {"nothing":[], "an emulation":["emulation"], "headers":["headers"], "both":["emulation", "headers"]};

// Stops a capture in `phase` and asks for the turn in the same moment. Answers the held time and what followed.
async function stopped(phase, stop, holds) {
  const all = await ready(), {f, grant, page, pass} = all, {TrustyEmulation} = f.ctx;
  const [silentFrom, {child, probing, waiting, bodies, ...ask}, ran = 0] = PHASES[phase];
  if (holds.includes("emulation")) assert.equal((await f.command("page_emulate", {grant, tab:7, ...EMULATE})).ok, true);
  if (holds.includes("headers")) await TrustyEmulation.holdForHeaders(7);
  const holder = waiting ? await TrustyEmulation.claim(7) : null, inject = f.chrome.scripting.executeScript;
  let look = null;
  if (probing) {
    f.chrome.scripting.executeScript = async props => {
      if (page.capturing && !look && props.func?.name === "pageProbe") await new Promise(done => { look = done; });
      return inject(props);
    };
  }
  page.log.length = 0;
  page.silentFrom = silentFrom;
  // After a lost link the answer has no port to go to, which the fixture reads as none.
  f.command("page_capture_network", {grant, tab:7, ...CAPTURE, ...ask}).catch(() => {});
  await settle();
  if (silentFrom) assert.equal(page.log.at(-1), silentFrom, "the capture does not wait there");
  if (child) f.chrome.debugger.onEvent.fire({tabId:7}, "Target.attachedToTarget", {sessionId:"S1", targetInfo:{type:"iframe"}});
  if (bodies) {
    for (const [method, more] of [["requestWillBeSent", {request:{url:"https://a.test/data", method:"GET", headers:{}}}],
      ["responseReceived", {response:{status:200, mimeType:"application/json", headers:{}}}], ["loadingFinished", {}]]) {
      f.chrome.debugger.onEvent.fire({tabId:7}, "Network." + method, {requestId:"r", timestamp:1, type:"XHR", ...more});
      page.silent = true;
    }
  }
  await settle();
  if (bodies) assert.equal(page.log.at(-1), "Network.getResponseBody");
  if (probing) assert.ok(look, "the capture did not look at the page");
  page.silent = true;
  await pass(ran);
  assert.deepEqual(page.outcomes, [], "the capture ended by itself");
  const from = f.clock.now, before = page.log.length;
  STOPS[stop](all);
  if (holds.includes("headers")) void TrustyEmulation.releaseHeaders(7);
  // Silence is the page's; a new attachment is answered.
  page.silent = false;
  page.silentFrom = null;
  page.attachHangs = probing || waiting;
  const {sendCommand} = f.chrome.debugger;
  f.chrome.debugger.sendCommand = async (...args) => {
    const silent = !turn, answer = await sendCommand(...args);
    return silent ? new Promise(done => page.unanswered.push(done)) : answer;
  };
  let turn = null, refused = null;
  if (probing || waiting) await settle();
  const atOnce = page.outcomes.length > 0;
  if (holder) f.ctx.setTimeout(() => void holder.release(holder.own), HOLDER);
  // The next command comes as the page answers the look, 3 s after the stop.
  if (probing) {
    await pass(3000);
    look();
    await settle();
  }
  const asked = f.clock.now;
  TrustyEmulation.claim(7).then(got => { turn = got; }, error => { refused = error.message; });
  await pass(20000, () => turn || refused);
  const held = f.clock.now - from, waited = f.clock.now - asked, at = page.log.length, on = page.attached;
  // The old capture's answers come now, and any timer it left.
  for (const done of page.unanswered) done({});
  await pass(20000);
  return {...all, held, waited, atOnce, refused, on, still:page.attached, after:page.log.slice(before, at), late:page.log.slice(at), turn};
}

for (const [stop] of Object.entries(STOPS)) {
  test(`a capture stopped by ${stop} frees its turn within 2 s in every phase while Chrome is silent`, {timeout:120000}, async t => {
    const wrong = [];
    for (const phase of Object.keys(PHASES)) {
      const times = [];
      for (const [what, holds] of Object.entries(HOLDS)) {
        const early = PHASES[phase][1].probing || PHASES[phase][1].waiting;
        if (phase === "attaching" && holds.length > 0) continue; // A held attachment is shared; nothing attaches.
        const r = await stopped(phase, stop, holds), name = `${phase}, held: ${what}`;
        times.push(`${what} ${r.refused ? "REFUSED " + r.refused + " after " : ""}${r.held}`);
        const bad = (why, seen) => wrong.push(`${name}: ${why}: ${JSON.stringify(seen)}`);
        if (r.refused || r.waited > (PHASES[phase][1].waiting ? HOLDER : early ? 0 : FREE)) bad("the turn was not free in time", [r.held, r.refused]);
        if (!r.on || !r.still) bad("the next command has no attachment", [r.on, r.still, r.after, r.late]);
        if (early && (!r.atOnce || r.after.filter(m => m === "attach").length > 1)) bad("it did not end before its turn", r.after);
        if (PHASES[phase][1].waiting && r.held < HOLDER) bad("the next command did not wait for the one before", r.held);
        const prepared = r.after.filter(m => /^(Page\.(enable|reload|getFrameTree)|Fetch\.enable)$/.test(m));
        if (prepared.length > 0) bad("it went on preparing", prepared);
        // What it still undoes after a late answer changes nothing for the next user.
        if (r.late.some(m => m !== "Fetch.disable" && m !== "Network.setBypassServiceWorker")) bad("it disturbed the next user", r.late);
        const [halt, unhold] = ["Page.stopLoading", "Fetch.disable"].map(m => r.after.indexOf(m));
        if (phase.startsWith("reload sent") && !(halt >= 0 && (unhold > halt || unhold === -1))) bad("the order", r.after);
        if (r.page.sent > 0) bad("the form was sent again", r.after);
        if (r.page.outcomes.join() !== "capture_cancelled" && r.page.outcomes.join() !== "debugger_lost") bad("the outcome", r.page.outcomes);
      }
      t.diagnostic(`${phase}: ${times.join(", ")}`);
    }
    assert.deepEqual(wrong, []);
  });
}

test("a waiting capture that is stopped leaves the others their order", async () => {
  // The table of turns, since a turn left in it holds a header release up for good.
  const patch = (file, text) => text.replace("const turns = new Map()", "const turns = globalThis.testTurns = new Map()");
  const {f, grant, page, pass} = await ready({patch}), {claim} = f.ctx.TrustyEmulation, order = [];
  const user = name => claim(7).then(turn => { order.push(name); return turn; });
  const first = await user("first");
  void f.command("page_capture_network", {grant, tab:7, ...CAPTURE});
  await settle();
  const second = user("behind the capture");
  await f.ctx.TrustyNetCapture.cancelTab(7);
  await settle();
  assert.deepEqual(page.outcomes, ["capture_cancelled"]);
  const third = user("after the stop");
  await pass(1000);
  assert.deepEqual(order, ["first"], "a command went past the one before the capture");
  await first.release(first.own);
  await settle();
  assert.deepEqual(order, ["first", "behind the capture"]);
  await (await second).release(true);
  await settle();
  assert.deepEqual(order, ["first", "behind the capture", "after the stop"]);
  await (await third).release(true);
  // A capture stopped as the last of the queue leaves nothing to wait for.
  const last = await user("last");
  page.outcomes.length = 0;
  void f.command("page_capture_network", {grant, tab:7, ...CAPTURE});
  await settle();
  await f.ctx.TrustyNetCapture.cancelTab(7);
  await settle();
  await last.release(true);
  await settle();
  assert.equal(f.ctx.testTurns.size, 0);
  const from = f.clock.now;
  await (await user("next")).release(true);
  assert.equal(f.clock.now, from);
  assert.equal(page.attached, false);
});

// The grant's emulation on another tab does not answer its reset; the capture must not wait for that first.
test("a grant's end stops its capture before it resets the grant's emulation", async () => {
  const {f, grant, page, pass} = await ready();
  assert.equal((await f.command("page_emulate", {grant, tab:8, ...EMULATE})).ok, true);
  void f.command("page_capture_network", {grant, tab:7, ...CAPTURE});
  await settle();
  page.silent = true;
  const from = f.clock.now;
  void f.command("grant_end", {grant, reason:"revoked", last:false});
  await settle();
  await pass(LIMIT, () => !page.attached);
  assert.equal(page.attached, false);
  assert.equal(f.clock.now - from, FREE);
});

// A capture with `reload` whose command `method` is not answered, stopped there by the end of its grant.
async function stuck(method) {
  const all = await ready(), {f, grant, page} = all;
  page.silentFrom = method;
  void f.command("page_capture_network", {grant, tab:7, ...CAPTURE, reload:true});
  await settle();
  assert.equal(page.log.at(-1), method);
  page.silent = false;
  page.silentFrom = null;
  const [answer] = page.unanswered.splice(0);
  return {...all, answer:() => answer(method === "Page.getFrameTree" ? {frameTree:{frame:{id:"F1"}}} : {}),
    end:() => { void f.command("grant_end", {grant, reason:"revoked", last:false}); }};
}

test("an answer that comes while a stopped capture takes its preparation back starts no more of it", async () => {
  for (const method of ["Network.enable", "Page.enable", "Page.getFrameTree", "Network.setBypassServiceWorker"]) {
    const {page, pass, answer, end} = await stuck(method), from = page.log.length;
    page.silentFrom = method === "Page.getFrameTree" ? "Fetch.disable" : "Target.setAutoAttach"; // Of the teardown.
    if (method === "Network.setBypassServiceWorker") page.silentFrom = "Fetch.disable";
    end();
    await settle();
    answer();
    await pass(5000);
    const sent = page.log.slice(from);
    assert.deepEqual(sent.filter(m => /^(Page\.(enable|getFrameTree|reload)|Fetch\.enable)$/.test(m)), [], `${method}: ${sent}`);
    assert.deepEqual([page.attached, page.outcomes.join()], [false, "capture_cancelled"], method);
  }
});

test("the late answer of a stopped capture leaves a next capture's held form alone", async () => {
  for (const moment of ["Page.getFrameTree", "Page.reload"]) {
    const {f, other, page, pass, answer, end} = await stuck("Fetch.enable");
    const from = page.log.length;
    end();
    await settle();
    let reply = null;
    void f.command("page_capture_network", {grant:other, tab:7, ...CAPTURE, reload:true, window_ms:1000}).then(r => { reply = r; });
    await pass(LIMIT, () => page.log.slice(from).includes(moment));
    assert.ok(page.log.slice(from).includes(moment), `the next capture did not reach ${moment}: ${page.log}`);
    answer();
    await pass(20000, () => reply);
    assert.ok(page.log.slice(from).includes("Page.reload"), "the next capture did not reload");
    assert.equal(page.sent, 0, `${moment}: the form was sent again: ${page.log.slice(from)}`);
    assert.deepEqual([reply.error, reply.cause], ["ReloadRefused", "unconfirmed"], JSON.stringify(reply));
  }
});

// Chrome rejects the newer reload, though its form may be on its way, and the teardown first waits for a child frame.
test("the late answer of a stopped capture leaves the form alone while a next capture ends", async () => {
  const {f, other, page, pass, answer, end} = await stuck("Fetch.enable"), from = page.log.length;
  end();
  await settle();
  page.fails = "Page.reload";
  void f.command("page_capture_network", {grant:other, tab:7, ...CAPTURE, reload:true});
  await pass(LIMIT, () => page.log.slice(from).includes("Page.getFrameTree"));
  f.chrome.debugger.onEvent.fire({tabId:7}, "Target.attachedToTarget", {sessionId:"S1", targetInfo:{type:"iframe"}});
  const {sendCommand} = f.chrome.debugger;
  f.chrome.debugger.sendCommand = async (target, method, params) => {
    const got = await sendCommand(target, method, params);
    return target.sessionId ? new Promise(() => {}) : got;
  };
  await pass(LIMIT, () => page.log.slice(from).includes("S1 Network.disable"));
  assert.ok(page.log.slice(from).includes("S1 Network.disable"), `no teardown: ${page.log.slice(from)}`);
  assert.equal(page.form, true, "the form was already stopped");
  answer();
  await pass(20000);
  assert.equal(page.sent, 0, `the form was sent again: ${page.log.slice(from)}`);
  assert.equal(page.form, false);
});
