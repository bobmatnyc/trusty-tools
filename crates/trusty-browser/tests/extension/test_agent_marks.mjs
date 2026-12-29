// #12983: the agent's tab group, working banner and pointer, against real Chromium.
// Why: the fake-Chrome tests cannot show that Chromium groups the tab, that the marks take no part in the hit
//   test a trusted click goes through, or that page_screenshot leaves them out of its pixels.
// What: opens background_click.html in a background tab, reads it (the tab shows the banner and stays out of the
//   group; a second copy opened by page_open_tab joins it),
//   clicks the button through the marks, then compares page_screenshot, taken within the pointer's second, with
//   raw captures taken with the marks shown and after they are cleared.
// Run: node --test crates/trusty-browser/tests/extension/test_agent_marks.mjs
// Test: `the agent's opened tab is grouped and its marks pass clicks through and stay out of screenshots`.
import assert from "node:assert/strict";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, paintedRead, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/background_click.html", import.meta.url));

// One page op through TrustyPages.commands, as the native port drives it; a refusal comes back as the reply.
const OP = `async ask => {
  const req = {id:1, email:"qa@example.org", grant:"g", ...ask};
  let reply;
  try { reply = await __qa.command(req); } catch (error) { reply = __qa.failure(req, error); }
  const [seen] = await chrome.scripting.executeScript({target:{tabId:ask.tab},
    func:() => document.body.dataset.clicks || "[]"});
  return {reply, clicks:JSON.parse(seen.result)};
}`;
// A viewport PNG taken straight over the debugger, with no concealment of the marks.
const RAW = `async tab => {
  await chrome.debugger.attach({tabId:tab}, "1.3");
  try {
    return (await chrome.debugger.sendCommand({tabId:tab}, "Page.captureScreenshot",
      {format:"png", captureBeyondViewport:false})).data;
  } finally { await chrome.debugger.detach({tabId:tab}); }
}`;

test("the agent's opened tab is grouped and its marks pass clicks through and stay out of screenshots", {timeout:90000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const {tab} = await run(OPEN, url);
    // #12440: a slow forced frame refuses NotPainted timed_out; read again, bounded (`paintedRead`).
    const {seen:read, all} = await paintedRead(run, OP, {op:"page_read", tab, document:null, scope_ref:null,
      max_chars:50000, viewport_only:false, include_text:false});
    assert.equal(read.reply.ok, true, all);
    const document = read.reply.result.document;
    const button = read.reply.result.elements.find(e => e.name === "Next photo")?.ref;
    assert.ok(button, JSON.stringify(read.reply.result.elements));

    // #12983 AC3: the tab was open before the agent acted on it, so it is not moved; a tab page_open_tab opens is.
    const GROUP = `async tab => {
      const {groupId} = await chrome.tabs.get(tab);
      if (groupId < 0) return null;
      const {title, color} = await chrome.tabGroups.get(groupId);
      return {title, color};
    }`;
    assert.equal(await run(GROUP, tab), null);
    const opened = await run(`async url => {
      const req = {id:2, email:"qa@example.org", grant:"g", op:"page_open_tab", url};
      try { return await __qa.command(req); } catch (error) { return __qa.failure(req, error); }
    }`, url);
    assert.equal(opened.ok, true, JSON.stringify(opened));
    assert.deepEqual(await run(GROUP, opened.result.tab), {title:"trusty-browser", color:"orange"});

    const host = await run(`async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
      const el = document.documentElement.lastElementChild, css = getComputedStyle(el);
      return {tag:el.localName, pointer:css.pointerEvents, border:css.borderTopWidth, glow:css.boxShadow, open:el.shadowRoot !== null};
    }}))[0].result`, tab);
    assert.deepEqual(host, {tag:"div", pointer:"none", border:"3px", glow:"rgba(183, 65, 14, 0.55) 0px 0px 28px 6px inset", open:false});

    // The glow and the banner move nothing: the page has the same boxes and scroll size with and without them.
    const BOXES = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
      const boxes = [...document.body.querySelectorAll("*")].map(e => { const b = e.getBoundingClientRect(); return [b.x, b.y, b.width, b.height]; });
      return {boxes, scroll:[document.documentElement.scrollWidth, document.documentElement.scrollHeight]};
    }}))[0].result`;
    const lit = await run(BOXES, tab);
    await run(`async tab => { await TrustyControlIndicator.conceal(tab, (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => 0}))[0].documentId, true); }`, tab);
    const dark = await run(BOXES, tab);
    await run(`async tab => { await TrustyControlIndicator.conceal(tab, (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => 0}))[0].documentId, false); }`, tab);
    assert.deepEqual(lit, dark, "the marks shift the page's layout");

    const click = await run(OP, {op:"page_click", tab, document, ref:button, dialog:"dismiss"});
    assert.equal(click.reply.ok, true, JSON.stringify(click.reply));
    assert.deepEqual(click.clicks, [{id:"button", trusted:true}], "the click did not reach the page through the marks");

    const shot = await run(OP, {op:"page_screenshot", tab, document});
    assert.equal(shot.reply.ok, true, JSON.stringify(shot.reply).slice(0, 500));
    const marked = await run(RAW, tab);
    await run(`async () => { await TrustyControlIndicator.clearAll(); await new Promise(done => setTimeout(done, 1500)); }`);
    const bare = await run(RAW, tab);
    assert.notEqual(marked, bare, "the marks never reached the page's pixels");
    assert.ok(shot.reply.result.data === bare, "page_screenshot shows the agent's marks");
  }));
