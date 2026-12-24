// #12440: page_read of a streamed page in a background tab, against real Chromium and the shipped extension.
// Why: a hidden tab draws no frames, so a Suspense swap that waits on one never runs and page_read returned
//   the loading fallback. The fake-Chrome tests cannot show that Chromium draws no frame for a background tab
//   or that the read's capture makes it draw one.
// What: launches Chromium (the Playwright download CI installs, or TRUSTY_CHROMIUM) headless with a copy of the
//   extension, over --remote-debugging-pipe, and attaches only to the extension's service worker. The
//   Playwright harness of the .py tests turns on focus emulation for every page it drives, which keeps a
//   background tab drawing, so it cannot reproduce this. The worker opens streamed_fallback.html in a new
//   background tab, checks the tab is hidden and still shows the fallback a second after load, then runs
//   page_read through TrustyPages.commands, as the native port drives it. The read must return the table, and
//   the tab must stay in the background. On a slow host the forced frame can outlast its 2 s bound; the read
//   then refuses NotPainted, reason timed_out, and the test reads again until it answers, at most READS times
//   (#12440: CI on macOS returned the fallback text once when the read still answered ok). No reply may be ok
//   with the fallback, and a failure prints every reply.
// Run: node --test crates/trusty-browser/tests/extension/test_streamed_read.mjs
// Test: `a background tab's read returns the streamed content, not the fallback`.
import assert from "node:assert/strict";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/streamed_fallback.html", import.meta.url));

// The most reads the test makes; each waits at most the 2 s frame bound, inside the 60 s test timeout.
const READS = 10;

const READ = `async tab => {
  const ask = {id:1, op:"page_read", email:"qa@example.org", grant:"g", tab, document:null, scope_ref:null,
    max_chars:50000, viewport_only:false, include_text:true};
  let reply;
  try { reply = await __qa.command(ask); } catch (error) { reply = __qa.failure(ask, error); }
  const [after] = await chrome.scripting.executeScript({target:{tabId:tab}, func:() => document.visibilityState});
  const active = (await chrome.tabs.query({active:true})).map(t => t.id);
  return {reply, visibility:after.result, active};
}`;

test("a background tab's read returns the streamed content, not the fallback", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const opened = await run(OPEN, url);
    // The harness must reproduce the bug's conditions, or the read below proves nothing.
    assert.equal(opened.visibility, "hidden", "the harness could not open a background tab");
    assert.match(opened.text, /Loading…/, "the swap ran without a frame forced; the harness reproduces nothing");
    // Condition-based: read again only while the read refuses NotPainted for a frame that outlasted its bound.
    const replies = [];
    let seen;
    do {
      seen = await run(READ, opened.tab);
      replies.push(seen.reply);
    } while (replies.length < READS && seen.reply.error === "NotPainted" && seen.reply.reason === "timed_out");
    const {reply, visibility, active} = seen, all = JSON.stringify(replies);
    for (const r of replies) assert.ok(r.ok === true || r.error === "NotPainted", all);
    assert.equal(reply.ok, true, all);
    assert.match(reply.result.text, /Admin role/, all);
    assert.doesNotMatch(reply.result.text, /Loading…/, all);
    assert.equal(reply.result.unpainted, undefined, all);
    // The read never brought the tab to the front.
    assert.equal(visibility, "hidden");
    assert.ok(!active.includes(opened.tab), JSON.stringify(active));
  }));
