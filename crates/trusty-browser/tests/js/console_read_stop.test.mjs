// The ends of a console read (extension/console_read.js, #11213; controls 15 and 16): after each one nothing is
// attached or left on, and a stop ends it within 2 s though Chrome answers nothing.
// Run: node --test crates/trusty-browser/tests/js/console_read_stop.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {getHeapSnapshot} from "node:v8";
import {EMULATE, ID, context, frame, log, main, open, request, response, thrown} from "./console_page.mjs";
import {settle} from "./fixture.mjs";

const LIMIT = 2000;
const STOPS = {
  "Cancel":({f}) => { f.chrome.runtime.onMessage.fire({type:"trusty-cancel", x:1, y:1}, {id:ID, frameId:0, tab:{id:7}}, () => {}); },
  "the end of the grant":({f, grant}) => { void f.command("grant_end", {grant, reason:"revoked", last:false}).catch(() => {}); },
  "a lost link":({f}) => { f.native.onDisconnect.fire(); },
  "an agent that left":({f, grant}) => { void f.command("page_console_stop", {grant, tab:7}).catch(() => {}); },
};
const ANSWER = {"Cancel":["OutcomeUnknown", "user_cancelled"], "the end of the grant":["BrowserDisconnected", "read_cancelled"],
  "an agent that left":["BrowserDisconnected", "read_cancelled"]};
// Holds until the tab's debugger turn is free, and gives the time that took.
async function freed(all, ms = 20000) {
  const {f, pass} = all, from = f.clock.now;
  let turn = null, refused = null;
  f.ctx.TrustyEmulation.claim(7).then(t => { turn = t; }, error => { refused = error.message; });
  await pass(ms, () => turn || refused);
  assert.equal(refused, null, "the next command was refused");
  await turn.release(turn.own);
  return f.clock.now - from;
}

for (const [name, stop] of Object.entries(STOPS)) {
  // From which command on Chrome is silent; null: only once the read records.
  for (const silent of [null, "Page.enable", "Network.enable", "Target.setAutoAttach", "Runtime.enable"]) {
    test(`a running read ends within 2 s on ${name}, Chrome silent from ${silent ?? "the recording"} on`, async () => {
      const all = await open(), {page, start, pass, clean, fire} = all;
      page.silent = silent;
      const one = await start({window_ms:30000});
      await pass(200);
      if (!silent) { fire([["Target.attachedToTarget", {sessionId:"S1", targetInfo:{type:"iframe"}}], log("x")]); await pass(100); }
      assert.equal(one.reply, null);
      page.mute = true;
      stop(all);
      const took = await freed(all);
      assert.ok(took < LIMIT, `${took} ms`);
      clean(name);
      if (ANSWER[name]) assert.deepEqual([one.reply.error, one.reply.reason], ANSWER[name]);
      if (!silent) for (const method of ["Runtime.disable", "S1 Runtime.disable", "S1 Network.disable", "Target.detachFromTarget", "Network.disable", "Page.disable"]) {
        assert.ok(page.log.includes(method), `${method} was not sent`);
      }
    });
  }
  test(`a read ended by ${name} while it waits attaches nothing, and the next command gets the turn`, async () => {
    const all = await open(), {f, page, start, pass, clean} = all;
    const holder = await f.ctx.TrustyEmulation.claim(7), before = page.attaches;
    const one = await start({window_ms:30000});
    stop(all);
    await pass(100);
    if (ANSWER[name]) assert.deepEqual([one.reply.error, one.reply.reason], ANSWER[name]);
    assert.equal(page.attaches, before, "the stopped read attached");
    let turn = null;
    f.ctx.TrustyEmulation.claim(7).then(t => { turn = t; });
    await holder.release(true);
    await pass(100);
    assert.ok(turn, "the next command did not get the turn");
    assert.ok(!page.log.includes("Runtime.enable"));
    await turn.release(turn.own);
    clean(name);
  });
  test(`a read ended by ${name} before its first look at the page never asks for the debugger`, async () => {
    const all = await open(), {f, page, start, pass} = all;
    let go;
    const {get} = f.chrome.tabs, wait = new Promise(done => { go = done; });
    f.chrome.tabs.get = async id => { await wait; return get(id); };
    await start({window_ms:30000});
    stop(all);
    await pass(100);
    go();
    await pass(100);
    assert.equal(page.attaches, 0);
  });
}

test("a stop of one grant or tab leaves the read of another alone", async () => {
  const {f, other, start, pass} = await open(), one = await start({window_ms:1000});
  const answer = await f.command("page_console_stop", {grant:other, tab:7});
  assert.deepEqual([answer.ok, answer.result, answer.tab], [true, {stopped:0}, 7]);
  assert.equal((await f.command("page_console_stop", {grant:other, tab:8})).result.stopped, 0);
  await pass(3000, () => one.reply);
  assert.equal(one.reply.ok, true);
});

test("a detach during the read is an error, never an empty result", async () => {
  for (const reason of ["canceled_by_user", "target_closed"]) {
    const {f, page, start, fire, pass, clean} = await open(), one = await start({window_ms:30000});
    fire([log("seen")]);
    f.chrome.debugger.onDetach.fire(reason);
    await pass(100);
    assert.deepEqual([one.reply.ok, one.reply.error, one.reply.reason], [false, "BrowserDisconnected", "debugger_detached"]);
    assert.ok(!JSON.stringify(one.reply).includes("seen"));
    assert.ok(page.log.length > 0);
    clean(reason);
  }
  // Our own detach, of which Chrome tells nobody.
  const {f, start, fire, pass, clean} = await open(), one = await start({window_ms:30000});
  fire([log("seen")]);
  await f.chrome.debugger.detach({tabId:7});
  await pass(100);
  assert.equal(one.reply.reason, "debugger_lost");
  assert.equal(f.chrome.debugger.detach.netcapWatched, undefined, "the watch stayed");
  clean("our own detach");
});

test("an attachment an emulation or headers hold stays, without Runtime, and goes with its release", async () => {
  const {f, grant, page, read, clean} = await open();
  assert.equal((await f.command("page_emulate", {grant, tab:7, ...EMULATE})).ok, true);
  assert.equal((await read()).ok, true);
  assert.deepEqual([page.attached, [...page.on]], [true, []]);
  await f.ctx.TrustyEmulation.reset(7); // What the broker's browser_release sends.
  clean("release after an emulated read");
  await f.ctx.TrustyEmulation.holdForHeaders(7);
  assert.equal((await read()).ok, true);
  assert.deepEqual([page.attached, [...page.on]], [true, ["tab Network"]]);
  assert.equal(page.log.filter(m => m === "Network.setBypassServiceWorker").length, 2, "the read did not renew the bypass");
  assert.equal(page.log.includes("Network.disable"), true, "the first read left Network on");
});

test("a start that Chrome never answers ends as an error and frees the tab", async () => {
  const {page, read, clean} = await open();
  page.silent = "Runtime.enable";
  const reply = await read([], {window_ms:0});
  assert.deepEqual([reply.error, reply.reason, reply.site], ["BrowserDisconnected", "start_timeout", "console.enable"]);
  clean("no answer");
});

test("a worker that starts again detaches what a read of the last one left", async () => {
  const {f, page} = await open();
  page.held.add(7);
  await f.ctx.TrustyEmulation.sweep();
  assert.equal(page.attached, false);
});

test("the banner covers the window, so the user can press Cancel until the end", async () => {
  const {f, start, pass} = await open(), one = await start({window_ms:30000});
  await settle();
  assert.equal(f.marks.findLast(m => m.action !== "clear")?.ttl_ms, 90000, JSON.stringify(f.marks));
  await pass(31000, () => one.reply);
});

// The bytes of the strings in the heap that hold `mark`: two copies of one text count twice.
async function stored(mark) {
  const chunks = [];
  for await (const chunk of getHeapSnapshot()) chunks.push(chunk);
  const {snapshot:{meta}, nodes, strings} = JSON.parse(Buffer.concat(chunks.map(c => Buffer.from(c))).toString("utf8"));
  const at = name => meta.node_fields.indexOf(name), types = meta.node_types[at("type")], wide = meta.node_fields.length;
  let bytes = 0;
  for (let i = 0; i < nodes.length; i += wide) {
    if (types[nodes[i + at("type")]].endsWith("string") && strings[nodes[i + at("name")]].includes(mark)) bytes += nodes[i + at("self_size")];
  }
  return bytes;
}

test("control 12: the buffer of the read stays under 1 MiB", {timeout:120000}, async () => {
  const MARK = "held-by-the-read";
  // `make` sends one kind of event: each is parsed by itself, so that equal strings in it are copies, as from Chrome.
  async function held(make, count, least) {
    const {f, page, start, fire, pass, clean} = await open({patch:(file, source) => file === "console_read.js"
      ? source.replace("resolve();\n      const counts", "await globalThis.__kept(); resolve();\n      const counts") : source});
    let bytes = null;
    f.ctx.__kept = async () => { bytes = await stored(MARK); };
    page.replay.push(context(frame(4, "https://child.test")));
    const one = await start({max_entries:200});
    for (let i = 0; i < count; i++) for (const event of make(i)) fire([JSON.parse(JSON.stringify(event))]);
    await pass(1000, () => bytes !== null);
    for (let i = 0; bytes === null && i < 1000; i++) await new Promise(done => setTimeout(done, 10));
    await pass(5000, () => one.reply);
    assert.equal(one.reply.ok, true);
    assert.ok(bytes > least && bytes < 1048576, `${make.name}: ${bytes} bytes of text are held`);
    clean(make.name);
    return one.reply.result.counts;
  }
  const url = (i, n) => `https://a.test/${MARK}/${i}/` + "p/".repeat(n);
  const stack = (i, n, one) => ({callFrames:Array.from({length:20}, (_, k) => ({url:url(one ? i : `${i}-${k}`, n), lineNumber:1, columnNumber:1}))});
  const oneUrl = i => [log("x", {stackTrace:stack(i, 10000, true), executionContextId:i % 2 ? 1 : 4})];
  const urls = i => [log("x", {stackTrace:stack(i, 1000, false), executionContextId:i % 2 ? 1 : 4})];
  const errors = i => [thrown(`${MARK} ${i}`, {url:url(i, 5000), stackTrace:stack(i, 5000, true)})];
  const texts = i => [log(`${MARK} ${i} ${"t ".repeat(32000)}`)];
  const requests = i => [request(`r${i}`, url(i, 1000)), ...(i % 10 ? [] : [response(`r${i}`, 500)])];
  assert.equal((await held(oneUrl, 100, 300000)).console, 100);
  assert.equal((await held(urls, 100, 300000)).console, 100);
  assert.equal((await held(errors, 100, 150000)).script_errors, 100);
  assert.equal((await held(texts, 20, 300000)).console, 20);
  assert.equal((await held(requests, 3000, 100000)).failed_requests, 300);
  const all = i => [...oneUrl(i), ...errors(i), ...requests(i), ...(i < 20 ? texts(i) : [])];
  assert.equal((await held(all, 1500, 600000)).script_errors, 1500);
  assert.equal(main.id, 1);
});

test("control 20: a read that stops before its document check answers DocumentChanged, with no entry and no count", async () => {
  const moved = ["Page.frameNavigated", {frame:{id:"F1", loaderId:"L3", url:"https://a.test/c"}}], b = context({...main, id:2});
  const ends = {navigated:[b, log("TEXT-OF-B", {executionContextId:2}), moved], cleared:[log("TEXT-OF-B"), ["Runtime.executionContextsCleared", {}]],
    flood:[b, ...Array(10001).fill(log("TEXT-OF-B", {executionContextId:2}))]};
  for (const [name, events] of Object.entries(ends)) {
    for (const doc of ["doc-c", "doc-7"]) { // Moved on by then, or not yet to be seen.
      const {f, page, read, clean} = await open(), attached = f.chrome.debugger.attach;
      f.chrome.debugger.attach = async t => { await attached(t); f.tabs.get(7).doc = doc; };
      page.replay.push(...events);
      const reply = await read([], {window_ms:0});
      assert.deepEqual([reply.ok, reply.error, reply.document], [false, "DocumentChanged", doc], `${name}: ${JSON.stringify(reply).slice(0, 300)}`);
      assert.ok(!/TEXT-OF-B|counts|console"/.test(JSON.stringify(reply)), JSON.stringify(reply));
      clean(name);
    }
  }
  // It stops while the check itself is under way.
  const {f, page, fire, start, pass, clean} = await open(), {executeScript} = f.chrome.scripting;
  page.replay.push(log("TEXT-OF-B"));
  let looks = 0;
  f.chrome.scripting.executeScript = async (...args) => {
    if (page.on.has("tab Runtime") && looks++ === 0) fire([moved]);
    return executeScript(...args);
  };
  const one = await start({window_ms:0});
  await pass(5000, () => one.reply);
  assert.equal(looks > 0, true);
  assert.equal(one.reply.error, "DocumentChanged", JSON.stringify(one.reply));
  clean("during the check");
});
