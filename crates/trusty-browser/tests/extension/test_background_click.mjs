// #12660: page_click and page_click_at in a tab the agent opened (a background tab), against real Chromium.
// Why: an agent-opened tab is created with active:false, so it is hidden and draws no frames. Every trusted
//   click there timed out while page_press, which runs as an injected script, worked. The fake-Chrome tests
//   answer every CDP command at once, so they cannot show a command Chromium holds for a frame.
// What: opens background_click.html in a background tab through the worker, reads it for refs, then sends
//   page_click on the link and on the button, and page_click_at on the button's centre from a screenshot.
//   Each must answer ok on the trusted path within the act bound, the page must log a trusted click for each,
//   and the tab must stay in the background.
// Run: node --test crates/trusty-browser/tests/extension/test_background_click.mjs
// Test: `a trusted click lands on a link and a button in a background tab`.
import assert from "node:assert/strict";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, paintedRead, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/background_click.html", import.meta.url));

// One page op through TrustyPages.commands, as the native port drives it; a refusal comes back as the reply.
const OP = `async ask => {
  const req = {id:1, email:"qa@example.org", grant:"g", ...ask};
  const started = Date.now();
  let reply;
  try { reply = await __qa.command(req); } catch (error) { reply = __qa.failure(req, error); }
  const [seen] = await chrome.scripting.executeScript({target:{tabId:ask.tab},
    func:() => [document.visibilityState, document.body.dataset.clicks || "[]"]});
  return {reply, ms:Date.now() - started, visibility:seen.result[0], clicks:JSON.parse(seen.result[1])};
}`;

test("a trusted click lands on a link and a button in a background tab", {timeout:90000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const opened = await run(OPEN, url);
    // The harness must reproduce the bug's conditions, or the clicks below prove nothing.
    assert.equal(opened.visibility, "hidden", "the harness could not open a background tab");
    const tab = opened.tab;
    // #12440: a slow forced frame refuses NotPainted timed_out; read again, bounded (`paintedRead`).
    const {seen:read, all} = await paintedRead(run, OP, {op:"page_read", tab, document:null, scope_ref:null,
      max_chars:50000, viewport_only:false, include_text:false});
    assert.equal(read.reply.ok, true, all);
    const document = read.reply.result.document;
    const ref = name => read.reply.result.elements.find(e => e.name === name)?.ref;
    const link = ref("Open gallery"), button = ref("Next photo");
    assert.ok(link && button, JSON.stringify(read.reply.result.elements));

    const expected = [];
    for (const [id, target] of [["link", link], ["button", button]]) {
      const click = await run(OP, {op:"page_click", tab, document, ref:target, dialog:"dismiss"});
      assert.equal(click.reply.ok, true, `page_click on the ${id}: ${JSON.stringify(click.reply)} after ${click.ms} ms`);
      assert.equal(click.reply.result.path, "trusted", JSON.stringify(click.reply));
      expected.push({id, trusted:true});
      assert.deepEqual(click.clicks, expected, `page_click on the ${id} did not reach the page`);
      assert.equal(click.visibility, "hidden", "page_click brought the tab to the front");
    }

    const shot = await run(OP, {op:"page_screenshot", tab, document});
    assert.equal(shot.reply.ok, true, JSON.stringify(shot.reply).slice(0, 500));
    const [centre] = await run(`async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
      const box = document.getElementById("button").getBoundingClientRect();
      return {x:box.left + box.width / 2, y:box.top + box.height / 2};
    }})).map(hit => hit.result)`, tab);
    const at = await run(OP, {op:"page_click_at", tab, document, x:centre.x, y:centre.y,
      metrics:shot.reply.result.metrics, dialog:"dismiss"});
    assert.equal(at.reply.ok, true, `page_click_at: ${JSON.stringify(at.reply)} after ${at.ms} ms`);
    expected.push({id:"button", trusted:true});
    assert.deepEqual(at.clicks, expected, "page_click_at did not reach the page");
    assert.equal(at.visibility, "hidden", "page_click_at brought the tab to the front");
  }));
