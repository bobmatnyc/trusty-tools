// A tab whose request headers were set and are not confirmed as removed goes to no session (#14102 N1): the late set,
// every page op, a lost port, a restarted worker, broker and browser, a closed tab, and each failure of a check. The
// shipped worker runs on a fake Chrome (lib/headers_worker.mjs), which applies a removal while a set still waits; the
// real order is checked in test_headers_live.mjs.
// Run: node --test crates/trusty-browser/tests/extension/test_headers_unconfirmed.mjs
import assert from "node:assert/strict";
import test from "node:test";
import vm from "node:vm";
import {NAME, VALUE, connected, gate, settle, worker} from "./lib/headers_worker.mjs";

const never = () => new Promise(() => {});
const B = {grant:"g-2"};
const ids = w => w.ofTab(7).map(r => r.id);
const marks = w => Object.keys(w.disk.header_tabs ?? {}).map(Number);
const probe = (w, options = B, tab = 7) => w.send("page_tab", {tab}, options);
// Session A's set and the clear after it get no answer; the port is lost and opens again. `wait` lets Chrome apply it.
async function unanswered(options) {
  const w = await connected(options), wait = gate();
  w.stall.install = wait.wait;
  assert.equal((await w.set()).error, "HeadersFailed");
  assert.equal((await w.clear()).error, "HeadersFailed");
  await w.drop();
  assert.ok(await w.again(), "never connected again");
  assert.deepEqual([w.standing, w.rules], [[0, 0], []], "the port opens: Chrome lists no rule");
  return Object.assign(w, {apply:async () => { delete w.stall.install; wait.open(); await settle(); }});
}
// The state every failure below starts from: a new worker finds the mark of a set that Chrome shows no rule of.
const LEFT = {header_tabs:{7:[41, 42]}};
function refused(reply, text) {
  assert.equal(reply?.error, "HeadersFailed", text ?? JSON.stringify(reply));
  assert.match(reply.cause, /not confirmed as removed, so no session can use the tab/);
  assert.match(reply.next, /once Chrome confirms the removal\. Closing the tab by hand also ends this/);
}

test("a tab whose set and clear Chrome never answered goes to no session", async () => {
  const w = await unanswered();
  w.landed = never(); // Chrome applies the set now, still without an answer,
  w.stall.remove = never(); // and answers no removal either.
  await w.apply();
  assert.equal(w.ofTab(7).length, 2, "the late set never applied");
  const b = await probe(w);
  assert.ok(!(b.ok && w.ofTab(7).length > 0), "session B has the tab and its requests carry session A's headers");
  refused(b);
  refused(await probe(w, {grant:"g-1"}), "the session that set them gets the tab");
  assert.equal((await probe(w, B, 8)).ok, true, "another tab is free");
  delete w.stall.remove;
  await w.pass(7000); // The unanswered removal gives its turn back.
  assert.equal((await probe(w)).ok, true, "a confirmed removal frees the tab");
  assert.deepEqual([w.rules, marks(w)], [[], []]);
  w.landed = null;
  assert.deepEqual((await w.set(7, undefined, undefined, B)).result, {active:1}, "the tab's queue goes on");
});

test("a set that has not applied yet keeps the tab, and its late answer frees it", async () => {
  const w = await unanswered();
  refused(await probe(w)); // The fake would confirm a removal here, before the set.
  assert.ok(!w.order.includes("remove"), "a removal ran ahead of the set");
  await w.apply();
  assert.ok(await w.until(() => w.rules.length === 0 && marks(w).length === 0 && w.attached.size === 0), "not undone");
  assert.equal((await probe(w)).ok, true);
});

test("the late answer of an old set leaves a newer one alone", async () => {
  const w = await unanswered(), answer = gate();
  w.landed = answer.wait;
  await w.apply();
  assert.equal((await probe(w)).ok, true);
  w.landed = null;
  assert.deepEqual((await w.set(7, undefined, undefined, B)).result, {active:1});
  answer.open();
  await w.pass(9000);
  assert.deepEqual([w.ofTab(7).length, (await probe(w)).ok], [2, true]);
});

test("every page op on an unconfirmed tab is refused", async () => {
  // The ops are sent through the shipped `command:inTime`; the edits only skip the field check and expose SPECS.
  const edits = [["!Object.entries(spec).every(([k, ok]) => ok(req[k]))", "false"],
    ["return {command:inTime, failure,", "return {specs:SPECS, command:inTime, failure,"]];
  const patch = (name, text) => name !== "pages.js" ? text : edits.reduce((now, [from, to]) => {
    // #14415: a changed source must fail here by name, not leave `specs` undefined.
    assert.equal(now.split(from).length - 1, 1, `extension/pages.js must hold this text once; update the test: ${from}`);
    return now.replace(from, to);
  }, text);
  const w = await worker({local:LEFT, patch});
  await w.handshake();
  w.stall.remove = never();
  const specs = Object.entries(vm.runInContext("pageOps().specs", w.ctx)).filter(([, spec]) => "tab" in spec);
  assert.ok(specs.length > 20, "the ops were not read");
  for (const [op, spec] of specs) {
    const fields = Object.fromEntries(Object.keys(spec).map(k => [k, null]));
    if (op === "page_headers") continue; // A set and a clear have their own test below.
    if (op === "tab_mark") continue; // #12983: names the banner or takes it away; it sends nothing for the page.
    if (op === "page_dom_stop") continue; // #14815: drops a held read; it sends nothing for the page.
    refused(await w.send(op, {...fields, tab:7}, B), op);
  }
});

test("a set on an unconfirmed tab is refused and a clear is tried", async () => {
  const w = await connected({local:LEFT});
  w.fail.remove = 2;
  refused(await w.set());
  assert.ok(!w.order.includes("install"));
  assert.equal((await w.clear()).error, "HeadersFailed");
  assert.deepEqual(marks(w), [7]);
  assert.deepEqual([(await w.clear()).result, marks(w)], [{active:0}, []]);
});

test("a set queued behind an unanswered one does not take its mark", async () => {
  const w = await connected(), list = gate();
  w.stall.install = never();
  w.stall.list = list.wait; // The second set comes before the first one is marked.
  const frame = {tab:7, origin:"https://app.example.test", headers:[{name:NAME, value:VALUE}], op:"page_headers",
    email:"qa@example.org", grant:"g-1"};
  void w.port().onMessage.fire({...frame, id:"first"});
  await w.pass(2000);
  void w.port().onMessage.fire({...frame, id:"second"});
  await w.pass(1000);
  delete w.stall.list;
  list.open();
  await w.pass(6000);
  const answer = id => w.sent.find(m => m.id === id);
  assert.equal(answer("first").error, "HeadersFailed");
  refused(answer("second"));
  assert.equal(w.order.filter(s => s === "install").length, 1);
  refused(await probe(w));
});

// The set of an earlier worker: the mark is all the new one has.
test("a restarted worker, broker or browser keeps the tab until a removal is confirmed", async () => {
  const old = await unanswered();
  assert.deepEqual(marks(old), [7]);
  for (const what of ["worker", "port"]) {
    // The browser's restart is the same start with no rule and a Chrome that answers; see the last lines.
    const w = await connected({local:old.disk});
    if (what === "port") { await w.drop(); assert.ok(await w.again()); }
    w.stall.remove = never();
    w.rules.push({id:old.disk.header_tabs[7][0], action:{}, condition:{tabIds:[7]}}); // It applies now.
    refused(await probe(w), what);
    delete w.stall.remove;
    await w.pass(7000);
    assert.equal((await probe(w)).ok, true, what);
    assert.deepEqual([w.rules, marks(w)], [[], []], what);
  }
  const w = await connected({local:old.disk}); // Chrome lists no rule: the removal is asked for all the same.
  assert.equal((await probe(w)).ok, true);
  assert.deepEqual([w.order.filter(s => s === "remove").length, marks(w)], [1, []]);
});

test("a new worker gives no rule id of an unconfirmed set again", async () => {
  const w = await connected({local:LEFT});
  await w.set(8);
  assert.ok(w.ofTab(8).every(r => r.id > 42), JSON.stringify(w.rules));
});

test("a set in force leaves the tab usable, also after a worker restart", async () => {
  const w = await connected();
  await w.set();
  assert.deepEqual([(await probe(w)).ok, ids(w), marks(w)], [true, w.disk.header_tabs[7], [7]]);
  const next = await connected({local:w.disk, rules:w.rules});
  assert.deepEqual([(await probe(next)).ok, next.rules, marks(next)], [true, [], []]);
});

test("a closed tab ends the state, while the worker runs or not", async () => {
  const w = await unanswered();
  w.tabs.delete(7);
  await w.chrome.tabs.onRemoved.fire(7);
  assert.deepEqual(marks(w), []);
  await w.apply();
  assert.ok(await w.until(() => w.rules.length === 0), "the late rules stayed");
  const missed = await connected({local:{header_tabs:{7:[1, 2], 99:[3, 4]}}});
  assert.deepEqual(marks(missed), [7], "only the closed tab's mark goes");
  // An error that is not the closed tab's keeps the mark.
  const other = await connected({local:{header_tabs:{99:[3, 4]}}, tabError:"Tabs cannot be queried right now"});
  assert.deepEqual(marks(other), [99]);
});

for (const [what, breaks] of [
  ["a removal Chrome refuses", w => { w.fail.remove = 1; return () => {}; }],
  ["a removal Chrome never answers", w => { w.stall.remove = never(); return () => { delete w.stall.remove; }; }],
  ["a removal that leaves the rules", w => {
    w.kept = true;
    w.rules.push({id:41, action:{}, condition:{tabIds:[7]}});
    return () => { w.kept = false; };
  }],
  ["a list Chrome refuses", w => { w.fail.list = 1; return () => {}; }],
  ["a list Chrome never answers", w => { w.stall.list = never(); return () => { delete w.stall.list; }; }],
]) {
  test(`${what} does not free the tab, and a later removal does`, async () => {
    const w = await connected({local:LEFT}), mend = breaks(w);
    const reply = await probe(w);
    refused(reply);
    assert.deepEqual(marks(w), [7]);
    for (const text of ["CANARY", VALUE, NAME, "Chrome says"]) assert.ok(!JSON.stringify([reply, w.logs]).includes(text));
    mend();
    await w.pass(7000); // A call without an answer gives its turn back.
    assert.equal((await probe(w)).ok, true);
    assert.deepEqual([w.rules, marks(w)], [[], []]);
  });
}

const alarm = w => w.chrome.alarms.onAlarm.fire({name:"reconnect"});
const count = (w, step) => w.order.filter(s => s === step).length;

test("rules that apply late go without any session, by the alarm", async () => {
  const w = await unanswered(), frames = w.sent.length;
  await alarm(w);
  await settle();
  assert.deepEqual([count(w, "remove"), marks(w)], [0, [7]], "a try ran ahead of the set, or ended the hold");
  w.landed = never();
  await w.apply();
  assert.equal(w.ofTab(7).length, 2, "the late set never applied");
  await alarm(w);
  await settle();
  assert.deepEqual([w.rules, marks(w)], [[], []], "the late rules stay in force while nobody asks for the tab");
  assert.deepEqual([w.standing.length, w.sent.length, w.port().closed], [2, frames, undefined], "the port was touched");
  assert.equal((await probe(w)).ok, true);
});

test("a retry that fails keeps the hold", async () => {
  const w = await unanswered();
  w.landed = never();
  await w.apply();
  w.landed = null;
  assert.deepEqual((await w.set(8)).result, {active:1});
  w.fail.remove = 1;
  await alarm(w);
  await settle();
  assert.deepEqual([w.ofTab(7).length, marks(w), count(w, "remove")], [2, [7, 8], 1], "refused");
  w.stall.remove = never();
  for (let minute = 0; minute < 5; minute++) {
    await alarm(w);
    await alarm(w); // Two at once share one try.
    if (minute === 2) assert.equal((await probe(w, B, 8)).ok, true, "another tab waits");
    await w.pass(60000);
  }
  assert.deepEqual([w.ofTab(7).length, w.ofTab(8).length, marks(w), w.standing.length], [2, 2, [7, 8], 2]);
  delete w.stall.remove;
  await alarm(w);
  await settle();
  assert.deepEqual([w.ofTab(7), w.ofTab(8).length, marks(w)], [[], 2, [8]], "the next try frees the tab, and only it");
});

test("the first alarm after a long silence of Chrome frees the tab", async () => {
  const w = await unanswered();
  w.stall.list = never(); // Chrome answers nothing,
  for (let minute = 0; minute < 10; minute++) {
    await alarm(w);
    await w.pass(10000);
    refused(await probe(w)); // and page ops run into its silence too.
    await w.pass(47000);
  }
  assert.deepEqual(marks(w), [7]);
  w.landed = never(); // Now it applies the set, still without an answer to it, and answers the rest.
  await w.apply();
  delete w.stall.list;
  assert.equal(w.ofTab(7).length, 2, "the late set never applied");
  await alarm(w);
  await settle();
  assert.deepEqual([w.rules, marks(w)], [[], []], "the late rules outlast the first alarm after the silence");
  assert.equal((await probe(w)).ok, true);
});

test("ops that wait for one tab share one removal", async () => {
  const w = await connected({local:LEFT});
  w.stall.remove = never();
  const replies = await Promise.all([probe(w), probe(w), probe(w, {grant:"g-1"})]);
  for (const reply of replies) refused(reply);
  assert.equal(w.order.filter(s => s === "remove").length, 1);
});

test("marks that cannot be read keep the port closed until they can", async () => {
  for (const [how, ms] of [[1, 100], [never(), 6900]]) {
    const w = await worker({local:LEFT, broken:{get:how}});
    await w.pass(ms);
    assert.deepEqual(w.standing, [], "a port opened without the marks");
    w.broken.get = 0;
    assert.ok(await w.until(() => w.standing.length === 1), "never connected");
    await w.handshake();
    w.fail.remove = 1;
    refused(await probe(w));
  }
});

test("a set whose mark is not stored is never sent", async () => {
  for (const [how, error] of [[1, "HeadersFailed"], [never(), "DebuggerBusy"]]) {
    const w = await connected();
    await w.set();
    const before = ids(w);
    w.broken.set = how;
    assert.equal((await w.set(7, [{name:"X-New", value:"n"}])).error, error);
    assert.deepEqual([ids(w), w.order.filter(s => s === "install").length], [before, 1], "the older set stands");
    assert.deepEqual(w.disk.header_tabs[7], before, "its mark went");
    w.broken.set = 0;
    assert.deepEqual([(await probe(w)).ok, (await w.clear()).result, w.rules], [true, {active:0}, []]);
  }
});

test("a mark that could not be dropped is cleared again by the next worker", async () => {
  const w = await connected();
  await w.set();
  w.broken.set = 1;
  assert.deepEqual([(await w.clear()).result, (await probe(w)).ok, marks(w)], [{active:0}, true, [7]]);
  const next = await connected({local:w.disk});
  assert.deepEqual([(await probe(next)).ok, marks(next)], [true, []]);
});
