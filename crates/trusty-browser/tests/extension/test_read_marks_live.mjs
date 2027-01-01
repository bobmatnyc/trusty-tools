// #14812: the agent's marks and their Cancel button during a page_read, in real Chromium with the shipped extension.
// Why: a read once hid the marks to learn which frames the page shows. A press on Cancel then went to the page, a page
//   could draw that out, and a worker that stopped meanwhile left the marks hidden.
// What: the page shows one cross-origin frame beside a hidden one in a shadow tree, so nothing places either of them.
//   `HOLD` lets the read stand still after the lookup of the frames, as with a frame that is slow to answer. `WATCH`
//   notes each change of the marks and of the button, at once and once per drawn frame.
// Run: node --test --test-concurrency=1 crates/trusty-browser/tests/extension/test_read_marks_live.mjs
// Test: `a press on Cancel while a read cannot place its frames cancels the tab and never reaches the page`,
//   `no read hides, moves, covers or disables the marks`.
import assert from "node:assert/strict";
import {createServer} from "node:http";
import test from "node:test";
import {BLOCKED, PRELUDE, button, cases, worked} from "./lib/cancel_live.mjs";
import {ASK, BUTTON} from "./lib/cancel_under.mjs";
import {OPEN, sleep, withChromium} from "./lib/chromium.mjs";

const READ = tab => ({op:"page_read", tab, document:null, scope_ref:null, max_chars:50000, viewport_only:false, include_text:true});
// Every injection after the next lookup of the frames waits for `__release()`; `__held` counts them.
const HOLD = `() => {
  globalThis.__held = 0;
  const gate = new Promise(done => { globalThis.__release = done; });
  const inject = globalThis.__inject ??= chrome.scripting.executeScript.bind(chrome.scripting);
  let looked = false;
  chrome.scripting.executeScript = async call => {
    const mine = call.func?.name;
    if (looked && ["pageInspect", "pageOnScreen"].includes(mine)) { __held++; await gate; }
    const hits = await inject(call);
    if (mine === "pageFrames") looked = true;
    return hits;
  };
}`;
const LET_GO = `() => { __release(); chrome.scripting.executeScript = __inject; }`;
const START = `ask => { (globalThis.__asked ??= []).push((${ASK})(ask)); }`;
const ANSWERS = `() => Promise.all(__asked.splice(0))`;
// `now` is the state of the marks; `__marks` in the content world gets each one that differs from the first.
const WATCH = `async tab => { await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
  const {host} = trustyOverlay, root = chrome.dom.openOrClosedShadowRoot(host), button = root.querySelector("button");
  const now = () => {
    const box = button.getBoundingClientRect(), css = getComputedStyle(button), x = box.left + box.width / 2, y = box.top + box.height / 2;
    return JSON.stringify([trustyOverlay.host === host, host.isConnected, getComputedStyle(host).display, css.visibility, css.pointerEvents,
      button.disabled, box.x, box.y, box.width, box.height, document.elementFromPoint(x, y) === host]);
  };
  const first = now(), log = globalThis.__marks = {first, looks:0, changes:[]};
  const look = () => { log.looks++; const state = now(); if (state !== first) log.changes.push(state); };
  const seen = new MutationObserver(look), all = {attributes:true, childList:true, subtree:true};
  seen.observe(host, all);
  seen.observe(root, all);
  const frame = () => { look(); requestAnimationFrame(frame); };
  requestAnimationFrame(frame);
}}); }`;
const MARKS = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => __marks}))[0].result`;
const CLICKS = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => document.body.dataset.clicks ?? ""}))[0].result`;

// Runs `body` with the page above; its frames are of another origin, which the extension may enter too.
async function withPage(t, body) {
  const send = (res, html) => { res.writeHead(200, {"Content-Type":"text/html"}); res.end(html); };
  const other = createServer((req, res) => send(res, `<title>F</title><p>${req.url === "/shown" ? "SHOWN" : "LEAK"}-TEXT</p>`));
  await new Promise(done => other.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${other.address().port}`;
  // The button lets no press bubble, so each press the document hears landed on the page.
  const page = `<title>T</title><style>html,body{height:100%}</style><p>TOP</p><div id="host"></div><script>
    for (const type of ["pointerdown", "click"]) document.addEventListener(type, e => {
      if (e.isTrusted) document.body.dataset.clicks = (document.body.dataset.clicks ?? "") + type + ",";
    });
    host.attachShadow({mode:"open"}).innerHTML = '<iframe src="${origin}/shown" width="300" height="90"></iframe>' +
      '<iframe src="${origin}/hidden" width="300" height="90" style="visibility:hidden"></iframe><div style="height:3000px"></div>' +
      '<iframe src="${origin}/shown" width="300" height="90"></iframe>';</script>`;
  try {
    await withChromium(t, null, body, {prelude:PRELUDE, serve:(_, res) => send(res, page)});
  } finally { other.closeAllConnections(); other.close(); }
}
async function held(run) {
  for (let i = 0; i < 100; i++) {
    if (await run("() => __held") > 0) return;
    await sleep(50);
  }
  assert.fail("the read never stood still");
}
function unplaced(reply) {
  assert.equal(reply.ok, true, JSON.stringify(reply));
  assert.doesNotMatch(reply.result.text, /LEAK|SHOWN/);
  assert.deepEqual(reply.result.text_omitted, [{kind:"unplaced_frame", count:3}]);
}

test("a press on Cancel while a read cannot place its frames cancels the tab and never reaches the page", {timeout:60000}, t =>
  withPage(t, async ({run, press, url}) => {
    const {tab} = await worked(run, url), at = await button(run, tab, "before the read");
    await run(HOLD);
    await run(START, READ(tab));
    await held(run);
    await press(url, at);
    await sleep(300);
    const blocked = await run(BLOCKED, tab), clicks = await run(CLICKS, tab);
    await run(LET_GO);
    const [reply] = await run(ANSWERS);
    assert.deepEqual({blocked, clicks, error:reply.error, reason:reply.reason},
      {blocked:true, clicks:"", error:"OutcomeUnknown", reason:"user_cancelled"});
  }));

test("no read hides, moves, covers or disables the marks", {timeout:120000}, t =>
  withPage(t, async ({run, url, restartWorker}) => {
    const each = cases(t), {tab} = await worked(run, url);
    const unchanged = async (run, what) => {
      const {looks, changes} = await run(MARKS, tab);
      t.diagnostic(`${what}: ${looks} looks, ${changes.length} changed`);
      assert.ok(looks > 0, "nothing was watched");
      assert.deepEqual([...new Set(changes)], []);
      assert.equal((await run(BUTTON, tab)).onTop, true);
    };
    await button(run, tab, "before the reads");
    await run(WATCH, tab);
    await each.run("frames that nothing places", async () => {
      const replies = [];
      for (let i = 0; i < 3; i++) replies.push(await run(ASK, READ(tab)));
      await unchanged(run, "three reads");
      replies.forEach(unplaced);
    });
    await each.run("two reads at once", async () => {
      const replies = [];
      for (const gap of [0, 60]) {
        await run(START, READ(tab));
        await sleep(gap);
        await run(START, READ(tab));
        replies.push(...await run(ANSWERS));
      }
      await unchanged(run, "two reads at once");
      replies.forEach(unplaced);
    });
    await each.run("a frame slow to answer", async () => {
      await run(HOLD);
      await run(START, READ(tab));
      await held(run);
      await sleep(1000);
      await unchanged(run, "while the read stands still");
      await run(LET_GO);
      unplaced((await run(ANSWERS))[0]);
      await unchanged(run, "after it");
    });
    await each.run("a worker that stops", async () => {
      await run(HOLD);
      await run(START, READ(tab));
      await held(run);
      const again = await restartWorker();
      assert.equal(await again("() => typeof __held"), "undefined", "the same worker");
      await unchanged(again, "after the stop");
      await again(OPEN, url + "other"); // Installs the commands in the new worker.
      assert.equal((await again(ASK, {...READ(tab), include_text:false})).ok, true);
      await unchanged(again, "after the next read");
    });
    each.end();
  }));
