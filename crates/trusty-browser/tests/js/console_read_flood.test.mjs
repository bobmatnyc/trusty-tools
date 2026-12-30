// The work and the memory of one console read are bounded whatever the page logs (extension/console_read.js,
// #11213 F1): its clean-up runs in slices, so Cancel and other tabs go on, and the reply holds the newest messages.
// Times are real here; the timers of the read are virtual (console_page.mjs).
// Run: node --test crates/trusty-browser/tests/js/console_read_flood.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {ID, failure, log, open, request, thrown} from "./console_page.mjs";

const KB64 = 64 * 1024, LIMIT = 2000;
const words = (n, mark = "") => (mark + " some words of a page ".repeat(3000)).slice(0, n);
const stack = (i, n = 20) => ({callFrames:Array.from({length:n}, (_, k) => ({url:`https://a.test/${i}/${k}/`.padEnd(KB64, "p/"), lineNumber:1, columnNumber:1}))});
const cancel = f => f.chrome.runtime.onMessage.fire({type:"trusty-cancel", x:1, y:1}, {id:ID, frameId:0, tab:{id:7}}, () => {});
// Longest time the worker thread was not free, in ms, while `work` ran.
async function longest(work) {
  let last = performance.now(), worst = 0, on = true;
  const tick = () => { const now = performance.now(); worst = Math.max(worst, now - last); last = now; if (on) setImmediate(tick); };
  tick();
  const out = await work();
  on = false;
  await new Promise(done => setImmediate(done));
  return {out, worst};
}
// Each event is a task of its own, as Chrome sends them.
async function flood(all, n, event) {
  for (let i = 0; i < n; i++) { all.fire(typeof event(i)[0] === "string" ? [event(i)] : event(i)); if (i % 10 === 9) await new Promise(done => setImmediate(done)); }
}

const FLOODS = {"118 messages of 64 KB":[118, i => log(words(KB64, `n${i} `))], "1,000 messages of 64 KB":[1000, i => log(words(KB64, `n${i} `))],
  "100 messages with 20 stack URLs of 64 KB":[100, i => log(`n${i} `, {stackTrace:stack(i)})],
  "400 messages with 20 stack URLs of 64 KB":[400, i => log(`n${i} `, {stackTrace:stack(i)})],
  "2,000 failed requests with a URL of 64 KB":[2000, i => [request(`r${i}`, `https://a.test/n${i}/`.padEnd(KB64, "p/")), failure(`r${i}`, "net::ERR_FAILED")]]};
for (const [name, [n, event]] of Object.entries(FLOODS)) {
  test(`${name}: the read ends in bounded time and the thread stays free`, async t => {
    const events = Array.from({length:n}, (_, i) => event(i)); // Not a cost of the read.
    const all = await open(), one = await all.start({max_entries:200}), start = performance.now();
    const {worst} = await longest(async () => {
      await flood(all, n, i => events[i]);
      await all.pass(40000, () => one.reply);
    });
    const took = performance.now() - start;
    t.diagnostic(`${Math.round(took)} ms in all, ${Math.round(worst)} ms the longest slice`);
    assert.equal(one.reply?.ok, true, JSON.stringify(one.reply).slice(0, 300));
    assert.ok(took < LIMIT * 1.5, `${took} ms`);
    assert.ok(worst < LIMIT / 4, `the thread was held for ${worst} ms`);
    const {counts, console:kept} = one.reply.result;
    if (name.includes("requests")) {
      assert.equal(counts.failed_requests, n);
      assert.match(one.reply.result.failed_requests.at(-1).url, new RegExp(`/n${n - 1}/`));
    } else {
      assert.equal(counts.console, n);
      assert.ok(kept.length > 0 && kept.at(-1).text.startsWith(`n${n - 1} `), JSON.stringify(kept.at(-1)).slice(0, 200));
    }
    all.clean(name);
  });
  test(`${name}: Cancel ends the read within 2 s, during the flood and during the clean-up after it`, async t => {
    const events = Array.from({length:n}, (_, i) => event(i));
    for (const when of ["flood", "clean-up"]) {
      const all = await open(), one = await all.start({max_entries:200, window_ms:when === "flood" ? 30000 : 0});
      let start = performance.now(); // The press waits behind every event of the flood.
      await flood(all, n, i => events[i]);
      if (when === "clean-up") {
        void all.pass(40000, () => one.reply);
        while (all.page.attached) await new Promise(done => setImmediate(done)); // The tab is free before the clean-up.
        start = performance.now();
      }
      cancel(all.f);
      await all.pass(LIMIT, () => one.reply);
      t.diagnostic(`${when}: ${Math.round(performance.now() - start)} ms from Cancel to the end`);
      assert.ok(performance.now() - start < LIMIT, when);
      assert.deepEqual([one.reply?.error, one.reply?.reason], ["OutcomeUnknown", "user_cancelled"], when);
      all.clean(when);
    }
  });
}

test("the newest messages stay, in order, for each kind and each frame, and the counts say how many there were", async () => {
  const {read} = await open(), n = 500, all = Array.from({length:n}, (_, i) => i);
  const r = (await read(all.flatMap(i => [log(`n${i}`), ...(i % 10 ? [] : [thrown(`e${i}`)]),
    ...(i % 100 ? [] : [request(`r${i}`, `https://a.test/n${i}x`), failure(`r${i}`, "net::ERR_FAILED")])]), {max_entries:100})).result;
  assert.deepEqual(r.script_errors.map(e => e.text), all.filter(i => i % 10 === 0).map(i => `Uncaught e${i}`));
  assert.deepEqual(r.failed_requests.map(e => e.url), [0, 100, 200, 300, 400].map(i => `https://a.test/n${i}x`));
  assert.deepEqual(r.console.map(e => e.text), all.slice(-45).map(i => `n${i}`));
  assert.deepEqual(r.counts, {script_errors:50, console:n, failed_requests:5});
});

test("a text or an address over 64 KiB is dropped whole, and no part of it is shown", async () => {
  const {read} = await open(), long = `https://a.test/${"seen/".repeat(14000)}`;
  const r = (await read([log("ok", {stackTrace:{callFrames:[{url:long, lineNumber:0, columnNumber:0}]}}), log(`seen ${long}`),
    request("1", long), failure("1", "net::ERR_FAILED"), log("d", {stackTrace:{callFrames:[{url:`data:text/javascript,${long}`, lineNumber:0, columnNumber:0}]}})])).result;
  assert.deepEqual(r.console.map(e => [e.text, e.stack[0]?.url]), [["ok", null], [null, "https://a.test/app.js"], ["d", "data:"]]);
  assert.equal(r.failed_requests[0].url, null);
  assert.ok(!JSON.stringify(r).includes("seen"));
});

test("the clean-up of a read ends after its time, and the messages it did not reach are left out", async () => {
  let now = 0;
  const patch = (file, source) => file === "console_read.js" ? source.replace("const text = raw.text === null", "globalThis.__cleaned(); const text = raw.text === null") : source;
  const {f, read} = await open({patch});
  f.ctx.__cleaned = () => { now += 1; f.clock.now += 300; }; // Each text takes 300 ms.
  const r = (await read(Array.from({length:50}, (_, i) => log(`n${i}`)))).result;
  assert.equal(now, 4);
  assert.deepEqual([r.console.map(e => e.text), r.counts.console], [["n46", "n47", "n48", "n49"], 50]);
});
