// #14415: page_screenshot of a hidden tab that nothing read, clicked or showed before, against real Chromium.
// Why: a static page in a hidden tab draws no frame, so on Linux a capture alone there can wait forever. A tab may
//   still have one frame to give, such as the agent's banner being drawn, and then the capture is answered: without
//   the second request 7 of 20 single screenshots of fresh tabs were refused on Chromium 160.
// What: each of TABS fresh background tabs takes one page_screenshot first. page_emulate (color scheme light, which
//   the fixture does not use) then holds the attachment, and three more follow in it. Each must answer a drawn PNG
//   within LIMIT ms, the tab stays hidden, and the page saw no mutation of its own content, no focus, visibility or
//   scroll event, and keeps its content and scroll position. The banner is left out: any page op appends it to the
//   root element, beside head and body, and each screenshot hides and shows it. At the measured 35 % for every
//   screenshot, code without the second request passes with a chance of about 1 in 5000. Resize is not checked: on macOS the debugging bar
//   resizes the page at any attach. For the same reason only the picture's width is compared with the metrics.
// Run: node --test crates/trusty-browser/tests/extension/test_hidden_screenshot.mjs
// Test: `screenshots of a hidden tab return a picture and leave the page alone`.
import assert from "node:assert/strict";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/background_click.html", import.meta.url));
const TABS = 5, LIMIT = 4000;

// The page's own view of what happens to it, kept in a page global so that the record changes no DOM. Answers the
// document id.
const RECORD = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", func:() => {
  const events = [], observer = new MutationObserver(() => events.push("mutation")), root = document.documentElement;
  for (const part of [document.head, document.body]) {
    observer.observe(part, {subtree:true, childList:true, attributes:true, characterData:true});
  }
  observer.observe(root, {attributes:true});
  // The page's own content: the root element without its children, head and body.
  const content = () => [root.cloneNode(false), document.head, document.body].map(part => part.outerHTML).join("");
  for (const type of ["focus", "blur", "scroll", "visibilitychange"]) {
    window.addEventListener(type, () => events.push(type), true);
  }
  window.__before = {events, content, html:content(), x:scrollX, y:scrollY};
}}))[0].documentId`;
const SEEN = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", func:() => ({
  events:window.__before.events, visibility:document.visibilityState,
  same:window.__before.content() === window.__before.html &&
    scrollX === window.__before.x && scrollY === window.__before.y})}))[0].result`;
const EMULATE = `async tab => (await __qa.command({id:1, email:"qa@example.org", grant:"g", op:"page_emulate", tab,
  javascript:true, color_scheme:"light", width:0, height:0})).ok`;
const SHOOT = `async ({tab, document}) => {
  const req = {id:1, email:"qa@example.org", grant:"g", op:"page_screenshot", tab, document};
  const started = Date.now();
  let reply;
  try { reply = await __qa.command(req); } catch (error) { reply = __qa.failure(req, error); }
  const ms = Date.now() - started;
  if (reply.ok !== true) return {reply, ms};
  const {data, metrics} = reply.result;
  const blob = new Blob([Uint8Array.from(atob(data), c => c.charCodeAt(0))], {type:"image/png"});
  const bitmap = await createImageBitmap(blob), {width, height} = bitmap;
  const context = new OffscreenCanvas(width, height).getContext("2d");
  context.drawImage(bitmap, 0, 0);
  const colours = new Set(new Uint32Array(context.getImageData(0, 0, width, height).data.buffer)).size;
  return {reply:{ok:true}, ms, png:data.startsWith("iVBORw0KGgo"), metrics, width, height, colours};
}`;

test("screenshots of a hidden tab return a picture and leave the page alone", {timeout:150000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    for (let i = 0; i < TABS; i++) {
      const {tab, visibility} = await run(OPEN, url);
      // The harness must reproduce the bug's conditions, or the picture proves nothing.
      assert.equal(visibility, "hidden", "the harness could not open a background tab");
      const document = await run(RECORD, tab);
      for (let n = 0; n < 4; n++) {
        if (n === 1) assert.equal(await run(EMULATE, tab), true);
        const shot = await run(SHOOT, {tab, document}), all = `tab ${i}, screenshot ${n}: ${JSON.stringify(shot)}`;
        assert.equal(shot.reply.ok, true, all);
        assert.ok(shot.ms < LIMIT, all);
        assert.equal(shot.png, true, all);
        assert.ok(shot.height > 0 && shot.colours > 1, "the picture is blank: " + all);
        assert.ok(Math.abs(shot.width - shot.metrics.css_width * shot.metrics.device_pixel_ratio) <= 1, all);
      }
      assert.deepEqual(await run(SEEN, tab), {events:[], visibility:"hidden", same:true}, `tab ${i}`);
      await run("id => chrome.tabs.remove(id)", tab);
    }
  }));
