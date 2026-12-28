// #12983: a stopped page_capture_network frees the tab's debugger turn while Chromium answers none of its commands.
// Why: only Chromium shows which commands a busy page leaves unanswered, and what becomes of a request it holds.
// What: a script of the page runs without a pause, so the page's process answers no command, from a chosen moment of the
//   capture on. The capture is stopped and the next command asks for the turn in the same step of the worker. The time
//   runs on the worker's clock from the stop until that command is attached, and must be below 2 s. A second timer in the
//   worker shows how late the worker itself ran: a miss counts unless the worker stood still for more than 250 ms, and is
//   then measured again, five times at most; without one sample that counts the test fails (lib/capture_stop.mjs).
//   A loopback server counts the POSTs before and after. A busy page cannot pass a press of the button on, so Cancel is
//   called in the worker.
// Run: node --test crates/trusty-browser/tests/extension/test_capture_stop_live.mjs
// Test: the measurement itself, without a browser: tests/js/capture_stop_measure.test.mjs.
import assert from "node:assert/strict";
import test from "node:test";
import {PRELUDE, cases} from "./lib/cancel_live.mjs";
import {MEASURE, measured, orderly} from "./lib/capture_stop.mjs";
import {OPEN, sleep, withChromium} from "./lib/chromium.mjs";

const BUSY = 6000;
// The form's result asks before it is left, so a reload of it waits for the busy page.
const RESULT = `<p>Done</p><script>addEventListener("beforeunload", () => {});</script>`;
function site() {
  const posts = [];
  return {posts, serve(req, res) {
    if (req.method === "POST") posts.push(req.url);
    req.resume();
    res.writeHead(200, {"Content-Type":"text/html; charset=utf-8"});
    res.end(req.method === "POST" ? RESULT : `<p>Start</p><form method="post" action="/done"><button>Send</button></form>`);
  }};
}
// Sends the page's form and waits for its result.
const SUBMIT = `async tab => {
  await chrome.scripting.executeScript({target:{tabId:tab}, func:() => { setTimeout(() => document.forms[0].requestSubmit(), 0); }});
  for (let i = 0; i < 100; i++) {
    await new Promise(done => setTimeout(done, 100));
    const [seen] = await chrome.scripting.executeScript({target:{tabId:tab},
      func:() => location.pathname === "/done" && document.readyState === "complete"}).catch(() => []);
    if (seen?.result) return;
  }
  throw new Error("the form's result never loaded");
}`;
// Answers once the page does, or fails after 20 s.
const BACK = `tab => Promise.race([
  chrome.scripting.executeScript({target:{tabId:tab}, func:() => location.pathname}).then(([seen]) => seen.result),
  new Promise((_, no) => setTimeout(() => no(new Error("the page never answered again")), 20000))])`;

// One stop, on a new tab for each measurement: the result of the form when the capture reloads.
async function stops(t, run, url, posts, what, ask) {
  const sample = await measured(async () => {
    const {tab} = await run(OPEN, url);
    if (ask.reload) await run(SUBMIT, tab);
    const before = posts.length, got = await run(MEASURE, {tab, busy:BUSY, at:null, withhold:null, ...ask});
    const path = await run(BACK, tab);
    await sleep(1500); // A form let go by the stop would have reached the server.
    assert.equal(posts.length, before, `the form was sent again: ${JSON.stringify(got)}`);
    assert.equal(path, ask.reload ? "/done" : "/");
    await run("tab => chrome.tabs.remove(tab)", tab);
    return got;
  }, text => t.diagnostic(`${what}: ${text}`));
  assert.ok(orderly(sample, ask.at === "Page.reload" || ask.withhold), `the commands: ${sample.all}`);
}

test("a stopped capture frees the debugger within 2 s while the page answers nothing", {timeout:400000}, t => {
  const {serve, posts} = site();
  return withChromium(t, null, async ({run, url}) => {
    const each = cases(t), all = [
      ["recording", {reload:false}, ["cancel", "grant", "link"]],
      ["the first command hangs", {reload:false, at:"Network.enable"}, ["cancel"]],
      ["preparing the reload", {reload:true, at:"Page.getFrameTree"}, ["cancel", "grant"]],
      ["the reload was sent", {reload:true, at:"Page.reload"}, ["cancel", "grant", "link"]],
    ];
    for (const [phase, ask, by] of all) {
      for (const stop of by) {
        const what = `${phase}, ${stop}`;
        await each.run(what, () => stops(t, run, url, posts, what, {...ask, stop}));
      }
    }
    assert.ok(posts.length > 0, "no form was sent at all");
    each.end();
  }, {prelude:PRELUDE, serve});
});

// Chromium holds the reload's POST; the refusal of it is withheld, so the stop alone decides what becomes of it.
test("a form Chromium holds when the capture is stopped is not sent", {timeout:180000}, t => {
  const {serve, posts} = site();
  return withChromium(t, null, async ({run, url}) => {
    const each = cases(t);
    for (const stop of ["cancel", "grant", "link"]) {
      await each.run(stop, () => stops(t, run, url, posts, stop, {reload:true, withhold:"Fetch.failRequest", stop}));
    }
    each.end();
  }, {prelude:PRELUDE, serve});
});
