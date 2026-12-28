// #12983: a command whose grant ends, or whose link is lost, while it is still prepared must not start.
// What: the shipped worker over the fake Chrome; one wait of the preparation is held open while the end arrives.
// Run: node --test crates/trusty-browser/tests/js/prepared_stop.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {codeFixture, connectGrant, settle} from "./fixture.mjs";

const CAPTURE = {document:"doc-7", window_ms:60000, until:"window", include_bodies:false, url_filter:null,
  max_body_bytes:1000, reload:true};
const OPS = {"page_capture_network":CAPTURE, "page_reload":{}};
// Holds the first call of `owner[name]` that `when` accepts, until `open()`.
function hold(owner, name, when = () => true) {
  const call = owner[name], wait = {reached:false};
  const gate = new Promise(done => { wait.open = done; });
  owner[name] = async (...args) => {
    if (!wait.reached && when(...args)) { wait.reached = true; await gate; }
    return call(...args);
  };
  return wait;
}
const WAITS = {
  "the look at its tab":f => hold(f.chrome.tabs, "get"),
  "the wait for its headers":f => hold(f.ctx.TrustyHeaders, "free"),
  "its banner":f => hold(f.chrome.scripting, "executeScript", props => Boolean(props.files)),
};
const end = (f, grant) => f.command("grant_end", {grant, reason:"revoked", last:false});
const ENDS = {
  "nothing":async () => {},
  "the grant's end":async (f, grant, wait) => { await end(f, grant); wait.open(); },
  // The preparation ends while the grant's row is still being removed.
  "the grant's end, its row still there":async (f, grant, wait) => {
    const row = hold(f.chrome.storage.session, "set"), ended = end(f, grant);
    await settle();
    assert.ok(row.reached && f.table()[grant], "the row is not being removed");
    wait.open();
    await settle();
    row.open();
    await ended;
  },
  "a lost link":async (f, _, wait) => { f.native.onDisconnect.fire(); await settle(); wait.open(); },
};
async function ready() {
  const f = await codeFixture(), {grant} = await connectGrant(f);
  f.chrome.debugger.onDetach = {addListener() {}, removeListener() {}};
  let started = 0;
  const {capture} = f.ctx.TrustyNetCapture;
  f.ctx.TrustyNetCapture.capture = (...args) => { started += 1; return capture(...args); };
  return {f, grant, acts:() => [started, f.cdp.length, (f.tabs.get(7).reloads ?? []).length]};
}
const shown = f => f.marks.reduce((on, m) => m.action === "show" ? true : m.action === "clear" ? false : on, false);

for (const [op, fields] of Object.entries(OPS)) {
  for (const [how, stop] of Object.entries(ENDS)) {
    test(`${op}: ${how} during its preparation ${how === "nothing" ? "leaves it as it was" : "keeps it from starting"}`, async () => {
      for (const [where, holdAt] of Object.entries(WAITS)) {
        const {f, grant, acts} = await ready(), wait = holdAt(f);
        let reply = null;
        // After a lost link nothing is sent, which the fixture reads as an error.
        const asked = f.command(op, {grant, tab:7, ...fields}).then(r => { reply = r; }, () => { reply = "none sent"; });
        await settle();
        assert.ok(wait.reached, `${where}: not reached`);
        assert.deepEqual(acts(), [0, 0, 0], where);
        await stop(f, grant, wait);
        wait.open();
        await settle();
        await settle();
        if (how === "nothing") {
          assert.ok(op === "page_reload" ? acts()[2] === 1 && reply?.ok : acts()[0] === 1 && acts()[1] > 0, `${where}: it did not start`);
          assert.equal(shown(f), true, where);
          continue;
        }
        assert.deepEqual(acts(), [0, 0, 0], `${where}: it started`);
        await asked;
        if (how === "a lost link") assert.equal(reply, "none sent", where);
        else assert.deepEqual([reply.ok, reply.error], [false, "UnknownGrant"], where);
        assert.equal(shown(f), false, `${where}: the banner stayed`);
      }
    });
  }
}

// Fires the reconnect timer and shakes hands on a new port, so that `valid` of the old one stays false.
async function relink(f) {
  const connect = f.chrome.runtime.connectNative;
  f.chrome.runtime.connectNative = name => { const port = connect(name); return name === "com.trusty.browser" ? {...port} : port; };
  f.native.onDisconnect.fire();
  await settle();
  const [key, timer] = [...f.timers].find(([, t]) => t.ms >= 200 && t.ms <= 1000);
  f.timers.delete(key);
  timer.fn();
  await settle();
  await settle();
  await f.handshake();
}

// #12983: the user must keep the Cancel button of a command that runs.
test("a command refused after a quick reconnect leaves the banner of a newer command in its tab", async () => {
  for (const [where, holdAt] of Object.entries(WAITS)) {
    const {f, grant, acts} = await ready(), wait = holdAt(f);
    void f.command("page_reload", {grant, tab:7}).catch(() => {});
    await settle();
    assert.ok(wait.reached, `${where}: not reached`);
    await relink(f);
    void f.command("page_capture_network", {grant, tab:7, ...CAPTURE, reload:false}).catch(() => {});
    await settle();
    await settle();
    assert.deepEqual([acts()[0], shown(f)], [1, true], `${where}: the newer command does not run`);
    wait.open();
    await settle();
    await settle();
    assert.equal(acts()[2], 0, `${where}: the old command started`);
    assert.equal(shown(f), true, `${where}: the newer command has no Cancel button`);
  }
});

test("the last of several refused commands takes the banner away", async () => {
  for (const how of ["the grant's end", "a quick reconnect"]) {
    const {f, grant} = await ready(), waits = [], run = f.chrome.scripting.executeScript;
    f.chrome.scripting.executeScript = async props => {
      if (props.files && waits.length < 2) await new Promise(done => { waits.push(done); });
      return run(props);
    };
    for (let i = 0; i < 2; i++) void f.command("page_reload", {grant, tab:7}).catch(() => {});
    await settle();
    assert.equal(waits.length, 2, how);
    await (how === "the grant's end" ? end(f, grant) : relink(f));
    waits[0]();
    await settle();
    await settle();
    assert.equal(shown(f), true, `${how}: the first refusal took the banner`);
    waits[1]();
    await settle();
    await settle();
    assert.equal(shown(f), false, `${how}: the banner stayed`);
  }
});

// #12983: the broker's name for the tab's holder is no command, but it must not outlive its link either.
test("a tab_mark whose link is lost while it waits neither names nor clears the tab's banner", async () => {
  for (const on of [true, false]) {
    const {f, grant} = await ready(), wait = hold(f.chrome.storage.session, "get", key => key === "grants");
    void f.command("tab_mark", {grant, tab:7, client:on ? "old-client" : null, project:null, on}).catch(() => {});
    await settle();
    assert.ok(wait.reached, "not reached");
    f.native.onDisconnect.fire();
    await settle();
    const {working} = f.ctx.TrustyControlIndicator;
    await working(7, grant);
    wait.open();
    await settle();
    await settle();
    assert.equal(shown(f), true, `on: ${on}`);
    await working(7, grant);
    assert.equal(f.marks.at(-1).client, undefined, `on: ${on}`);
  }
});
