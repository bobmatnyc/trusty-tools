// #14415: page_read of a hidden tab that nothing read, clicked or showed before, against real Chromium.
// Why: page_read first forces a frame with one capture (#12440). A static page in a hidden tab draws none, so that
//   capture could stay unanswered and the read refused NotPainted timed_out: 6 of 15 fresh tabs on Linux,
//   Chromium 160. test_streamed_read.mjs repeats such a read, so it does not show the fault.
// What: each of TABS fresh background tabs takes one page_read first. In the first HELD tabs, page_emulate (color
//   scheme light, which the fixture does not use) then holds the attachment, and three more reads follow in it, as in
//   test_hidden_screenshot.mjs. Every read must answer ok at its first try with the page's elements, and the tab
//   stays hidden. Without the second request only the first read of a fresh tab failed, in 5 of 36 tabs (14 %) on
//   Linux, Chromium 160. At that rate such code passes 5 tabs in 47 of 100 runs, and 25 tabs in about 2 of 100.
// Run: node --test crates/trusty-browser/tests/extension/test_hidden_read.mjs
// Test: `every read of a hidden tab answers at its first try`.
import assert from "node:assert/strict";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/background_click.html", import.meta.url));
const TABS = 25, HELD = 5;

const OP = `async ask => {
  const req = {id:1, email:"qa@example.org", grant:"g", ...ask};
  const started = Date.now();
  let reply;
  try { reply = await __qa.command(req); } catch (error) { reply = __qa.failure(req, error); }
  const [seen] = await chrome.scripting.executeScript({target:{tabId:ask.tab}, func:() => document.visibilityState});
  return {reply, ms:Date.now() - started, visibility:seen.result};
}`;

test("every read of a hidden tab answers at its first try", {timeout:120000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    for (let i = 0; i < TABS; i++) {
      const {tab, visibility} = await run(OPEN, url);
      // The harness must reproduce the bug's conditions, or the reads prove nothing.
      assert.equal(visibility, "hidden", "the harness could not open a background tab");
      for (let n = 0; n < (i < HELD ? 4 : 1); n++) {
        if (n === 1) {
          const held = await run(OP, {op:"page_emulate", tab, javascript:true, color_scheme:"light", width:0, height:0});
          assert.equal(held.reply.ok, true, JSON.stringify(held));
        }
        const read = await run(OP, {op:"page_read", tab, document:null, scope_ref:null, max_chars:50000,
          viewport_only:false, include_text:false});
        const all = `tab ${i}, read ${n}: ${JSON.stringify(read)}`;
        assert.equal(read.reply.ok, true, all);
        assert.ok(read.reply.result.elements.some(e => e.name === "Next photo"), all);
        assert.equal(read.visibility, "hidden", all);
      }
      await run("id => chrome.tabs.remove(id)", tab);
    }
  }));
