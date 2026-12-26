// #12983: after the user's Cancel no vault value stays on the tab. The shipped worker runs on a fake Chrome whose
// session rules can fail or stall (lib/headers_worker.mjs); a removal that is not confirmed holds the tab as #14102
// defined it. Time is virtual. Invented values.
// Run: node --test crates/trusty-browser/tests/extension/test_cancel_headers.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {ORIGIN, VALUE, connected, gate, settle} from "./lib/headers_worker.mjs";

const never = () => new Promise(() => {});
const press = (w, tab = 7) => w.chrome.runtime.onMessage.fire({type:"trusty-cancel", x:1, y:1},
  {id:"jabfhcolknbbdajilgpficniedhcfahc", frameId:0, tab:{id:tab}}, () => {});
const select = (w, tab = 7) => w.send("page_tab", {tab});
// The first browser_select after a Cancel is refused by name, whatever Chrome did.
const told = async w => assert.equal((await select(w)).error, "UserCancelled");
const marks = w => Object.keys(w.disk.header_tabs ?? {}).map(Number);
// The headers a request of `tab` to `url` would carry, by the rules in force.
const carried = (w, tab, url = ORIGIN + "/api") => w.rules
  .filter(r => r.condition.tabIds.includes(tab) && new RegExp(r.condition.regexFilter).test(url))
  .flatMap(r => r.action.requestHeaders.map(h => h.value));
// Runs `check` on the shipped source, then with `from` replaced, where it must fail an assertion.
async function guarded(check, file, from, to = "void 0") {
  await check({});
  let hit = 0;
  const patch = (name, text) => name !== file ? text : (hit += text.split(from).length - 1, text.replaceAll(from, to));
  await assert.rejects(check({patch}), {name:"AssertionError"}, `the check passes without: ${from}`);
  assert.ok(hit > 0, `not in ${file}: ${from}`);
}

test("after Cancel the rules are gone and a later request of the tab carries no value", () => guarded(async options => {
  const w = await connected(options);
  await w.set(7);
  await w.set(8);
  assert.deepEqual(carried(w, 7), [VALUE, VALUE]);
  await press(w);
  assert.ok(await w.until(() => w.ofTab(7).length === 0 && !w.attached.has(7) && marks(w).length === 1), "rules left");
  assert.deepEqual(carried(w, 7), []);
  // The other tab keeps its own, and the agent gets this one back without them.
  assert.deepEqual([carried(w, 8).length, marks(w), w.port().closed], [2, [8], undefined]);
  await told(w);
  assert.equal((await select(w)).ok, true);
  assert.deepEqual(carried(w, 7), []);
}, "cancel.js", "globalThis.TrustyHeaders?.cancelled(tab)"));

test("a removal Chrome does not confirm holds the tab until it is confirmed", () => guarded(async options => {
  for (const break_ of [
    w => { w.stall.remove = never(); }, // Never answered.
    w => { w.fail.remove = 1e6; }, // Refused.
    w => { w.kept = true; }]) { // Answered, and the rules stand.
    const w = await connected(options);
    await w.set(7);
    break_(w);
    await press(w);
    await told(w);
    // The user pressed Cancel: the tab is refused, and browser_select is not enough while a value can be sent.
    const refused = await select(w);
    assert.deepEqual([refused.ok, refused.error, refused.tab], [false, "HeadersFailed", 7]);
    assert.match(refused.cause, /not confirmed as removed/);
    assert.deepEqual([carried(w, 7).length, marks(w), w.port().closed], [2, [7], undefined]);
    assert.equal((await select(w, 8)).ok, true);
    delete w.stall.remove; w.fail.remove = 0; w.kept = false;
    let free = null;
    for (let i = 0; i < 4 && !free?.ok; i++) { await w.pass(3000); free = await select(w); }
    assert.equal(free.ok, true);
    assert.deepEqual([carried(w, 7), marks(w)], [[], []]);
  }
}, "cancel.js", "globalThis.TrustyHeaders?.cancelled(tab)"));

test("the hold stands at once, before Chrome or the tab's queue has answered anything", () => guarded(async options => {
  const w = await connected(options);
  await w.set(7);
  const list = gate();
  w.stall.list = list.wait;
  void w.port().onMessage.fire({id:"busy", op:"page_headers", email:"qa@example.org", grant:"g-1", tab:7, origin:ORIGIN,
    headers:[{name:"X-B", value:"b"}]}); // The queue is taken.
  await settle();
  await press(w);
  assert.equal(await w.ctx.TrustyHeaders.free(7).then(() => "free", e => e.message, w.pass(8000)), "HeadersFailed");
  assert.equal(w.sent.find(m => m.id === "busy").error, "UserCancelled");
  list.open();
  delete w.stall.list;
  await w.pass(9000);
  assert.deepEqual([carried(w, 7), marks(w)], [[], []]);
}, "headers.js", "if (marks.has(tab)) marks.get(tab).live = false;"));

test("a set under way at the Cancel is refused and leaves nothing", async () => {
  // Stalled at its permission checks, at the attach, or with Chrome already asked.
  for (const at of ["identity", "attach", "list", "install"]) {
    const w = await connected(), step = gate();
    w.stall[at] = step.wait;
    const pending = w.set(7);
    await settle();
    await press(w);
    step.open();
    const reply = await pending;
    assert.deepEqual([reply.error, reply.tab], ["UserCancelled", 7], at);
    delete w.stall[at];
    assert.ok(await w.until(() => w.ofTab(7).length === 0 && marks(w).length === 0), at);
    assert.equal(JSON.stringify(w.sent).includes(VALUE), false);
  }
});

test("a set whose debugger never attaches is refused at the Cancel, and a late attachment is given back", () =>
  guarded(async options => {
    const w = await connected(options), step = gate();
    w.stall.attach = step.wait;
    // Sent by hand: no time passes, so no bound can be what ends the set.
    void w.port().onMessage.fire({id:"stuck", op:"page_headers", email:"qa@example.org", grant:"g-1", tab:7, origin:ORIGIN,
      headers:[{name:"X-B", value:VALUE}]});
    await settle();
    await press(w);
    await settle();
    assert.equal(w.sent.find(m => m.id === "stuck")?.error, "UserCancelled", "the set waits for the attach");
    const cleared = await w.clear(7);
    assert.equal(cleared.result?.active, 0, JSON.stringify(cleared));
    delete w.stall.attach;
    step.open();
    assert.ok(await w.until(() => !w.attached.has(7) && !w.ctx.TrustyEmulation.held(7)), "the attachment stays");
    assert.deepEqual([w.rules, marks(w)], [[], []]);
    await told(w);
    assert.equal((await select(w)).ok, true);
    assert.equal((await w.set(7)).result?.active, 1);
    assert.equal(w.attached.has(7), true);
  }, "headers.js", "await job.wait(held);", "await held;"));

test("a debugger that attaches just after the Cancel of a set is given back", () => guarded(async options => {
  const w = await connected(options), step = gate();
  w.stall.attach = step.wait;
  void w.port().onMessage.fire({id:"stuck", op:"page_headers", email:"qa@example.org", grant:"g-1", tab:7, origin:ORIGIN,
    headers:[{name:"X-B", value:VALUE}]});
  await settle();
  await press(w);
  await settle();
  // No time has passed, so the attach is not one that emulation.js gave up on.
  delete w.stall.attach;
  step.open();
  await settle();
  assert.deepEqual([w.order.includes("attach"), w.attached.has(7), w.ctx.TrustyEmulation.held(7)], [true, false, false]);
}, "headers.js", "job.dead && queued", "false && queued"));

test("a set waiting for the tab to be free is stopped by a Cancel, and a set after it is refused", async () => {
  const w = await connected({local:{header_tabs:{7:[4, 5]}}}), step = gate();
  w.stall.remove = step.wait;
  const pending = w.set(7);
  await settle();
  await press(w);
  step.open();
  assert.equal((await pending).error, "UserCancelled");
  assert.equal((await w.set(7)).error, "UserCancelled");
  assert.deepEqual([w.rules, w.order.includes("install")], [[], false]);
});

test("the broker's clear on a cancelled tab is confirmed only when the rules are gone", async () => {
  const w = await connected();
  await w.set(7);
  w.kept = true;
  await press(w);
  assert.equal((await w.clear(7)).error, "HeadersFailed");
  w.kept = false;
  let cleared;
  for (let i = 0; i < 4 && !cleared?.ok; i++) { await w.pass(3000); cleared = await w.clear(7); }
  assert.equal(cleared.result.active, 0);
  assert.match(cleared.result.user_cancelled, /Ask the user/);
  assert.deepEqual(w.rules, []);
});

test("a hold outlives the lost link although the cancelled state does not", async () => {
  const w = await connected();
  await w.set(7);
  w.stall.remove = never();
  await press(w);
  await w.drop();
  assert.equal(w.ctx.TrustyCancel.blocked(7), false);
  assert.deepEqual(marks(w), [7]);
});
