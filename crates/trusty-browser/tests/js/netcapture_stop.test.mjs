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
const CAPTURE = {document:"doc-7", window_ms:60000, until:"window", include_bodies:false, url_filter:null,
  max_body_bytes:1000, reload:false};
const EMULATE = {javascript:false, color_scheme:"dark", width:0, height:0};

async function ready() {
  const f = await codeFixture(), {grant} = await connectGrant(f), other = seedRow(f, "g-other");
  // `form`: a submitted form the reload would send again, on its way or held. Only Page.stopLoading drops it;
  //   Fetch.disable and a detach let it go to the server.
  const page = {attached:false, silentFrom:null, silent:false, form:false, sent:0, log:[], unanswered:[], outcomes:[]};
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
    attach:async () => {
      page.log.push("attach");
      if (page.attached) throw new Error("Another debugger is already attached to the tab with id: 7.");
      await wait("attach");
      page.attached = true;
    },
    detach:async () => {
      page.log.push("detach");
      if (!page.attached) throw new Error("Debugger is not attached to the tab with id: 7.");
      page.attached = false;
      letGo();
    },
    sendCommand:async ({sessionId}, method) => {
      if (!page.attached) throw new Error("Debugger is not attached to the tab with id: 7.");
      page.log.push(sessionId ? `${sessionId} ${method}` : method);
      if (method === "Page.reload") page.form = true;
      if (method === "Page.stopLoading") page.form = false;
      if (method === "Fetch.disable") letGo();
      await wait(method);
      return method === "Page.getFrameTree" ? {frameTree:{frame:{id:"F1"}}} : {};
    },
  });
  const capture = f.ctx.TrustyNetCapture.capture;
  f.ctx.TrustyNetCapture.capture = (...args) => {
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
  "its own teardown":[null, {window_ms:1000}, 1500],
};
const HOLDS = {"nothing":[], "an emulation":["emulation"], "headers":["headers"], "both":["emulation", "headers"]};

// Stops a capture in `phase` and asks for the turn in the same moment. Answers the held time and what followed.
async function stopped(phase, stop, holds) {
  const all = await ready(), {f, grant, page, pass} = all, {TrustyEmulation} = f.ctx;
  const [silentFrom, {child, ...ask}, ran = 0] = PHASES[phase];
  if (holds.includes("emulation")) assert.equal((await f.command("page_emulate", {grant, tab:7, ...EMULATE})).ok, true);
  if (holds.includes("headers")) await TrustyEmulation.holdForHeaders(7);
  page.log.length = 0;
  page.silentFrom = silentFrom;
  void f.command("page_capture_network", {grant, tab:7, ...CAPTURE, ...ask});
  await settle();
  if (silentFrom) assert.equal(page.log.at(-1), silentFrom, "the capture does not wait there");
  if (child) f.chrome.debugger.onEvent.fire({tabId:7}, "Target.attachedToTarget", {sessionId:"S1", targetInfo:{type:"iframe"}});
  await settle();
  page.silent = true;
  await pass(ran);
  assert.deepEqual(page.outcomes, [], "the capture ended by itself");
  const from = f.clock.now, before = page.log.length;
  STOPS[stop](all);
  if (holds.includes("headers")) void TrustyEmulation.releaseHeaders(7);
  // Silence is the page's; a new attachment is answered.
  page.silent = false;
  page.silentFrom = null;
  const {sendCommand} = f.chrome.debugger;
  f.chrome.debugger.sendCommand = async (...args) => {
    const silent = !turn, answer = await sendCommand(...args);
    return silent ? new Promise(done => page.unanswered.push(done)) : answer;
  };
  let turn = null, refused = null;
  TrustyEmulation.claim(7).then(got => { turn = got; }, error => { refused = error.message; });
  await pass(20000, () => turn || refused);
  const held = f.clock.now - from, at = page.log.length, on = page.attached;
  // The old capture's answers come now, and any timer it left.
  for (const done of page.unanswered) done({});
  await pass(20000);
  return {...all, held, refused, on, still:page.attached, after:page.log.slice(before, at), late:page.log.slice(at), turn};
}

for (const [stop] of Object.entries(STOPS)) {
  test(`a capture stopped by ${stop} frees its turn within 2 s in every phase while Chrome is silent`, {timeout:120000}, async t => {
    const wrong = [];
    for (const phase of Object.keys(PHASES)) {
      const times = [];
      for (const [what, holds] of Object.entries(HOLDS)) {
        if (phase === "attaching" && holds.length > 0) continue; // A held attachment is shared; nothing attaches.
        const r = await stopped(phase, stop, holds), name = `${phase}, held: ${what}`;
        times.push(`${what} ${r.refused ? "REFUSED " + r.refused + " after " : ""}${r.held}`);
        const bad = (why, seen) => wrong.push(`${name}: ${why}: ${JSON.stringify(seen)}`);
        if (r.refused || r.held >= LIMIT) bad("the turn was not free in time", [r.held, r.refused]);
        if (!r.on || !r.still) bad("the next command has no attachment", [r.on, r.still, r.after, r.late]);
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
