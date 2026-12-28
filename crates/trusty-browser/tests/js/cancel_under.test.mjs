// #12983: the check that test_cancel_live.mjs makes in real Chromium, on a stand-in page: it passes on the shipped
// extension and fails when any look past the marks is taken out, so a run in Chromium cannot pass by a missed target.
// Run: node --test crates/trusty-browser/tests/js/cancel_under.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {BUTTON, ASK, HIDE, PLACE, SEEN, underButton} from "../extension/lib/cancel_under.mjs";
import {codeFixture, connectGrant, plain} from "./fixture.mjs";
import {underOverlay} from "./overlay_page.mjs";

const SKIP = "own = globalThis.trustyOverlay?.host";
const readSource = await readFile(new URL("../../extension/pages_read.js", import.meta.url), "utf8");

// `miss`: how far beside the button's middle the target lands.
async function check({patch = (_, text) => text, miss = 0} = {}) {
  const f = await codeFixture({patch}), {grant} = await connectGrant(f), page = underOverlay(true);
  const [covered] = patch("pages_read.js", readSource).match(/function covered\(el\) \{[\s\S]*?\n    \}/);
  const metrics = {css_width:800, css_height:600, device_pixel_ratio:1, scroll_x:0, scroll_y:0};
  let target = "target", clicks = "", text = "";
  page.button = {left:430, top:10, width:60, height:16};
  const inside = (func, args) => plain(page.run(func, args));
  f.tabs.get(7).byFunc = {pageTarget:inside, pageFocus:inside, pageScriptClick:inside, pageView:{ok:true, metrics}};
  f.chrome.tabs.getZoom = async () => 1;
  f.chrome.debugger.sendCommand = async (_, method, params) => {
    if (method === "Page.captureScreenshot") return {data:"iVBORw0KGgo="};
    if (params?.type === "mouseReleased") clicks += target + ",";
    if (method === "Input.insertText") text += params.text;
    return {};
  };
  const scripts = new Map([
    [ASK, async ({op, ...fields}) => {
      if (op === "page_read" || op === "page_find") {
        const entry = {name:"Under Cancel", ref:"1.0", ...(vm.runInNewContext(`(${covered})(el)`, {...page.world, el:page.el}) && {covered:true})};
        f.tabs.get(7).readResult = {origin:"https://a.test", url:"https://a.test/", title:"t", text:"", elements:[entry], matches:[entry], truncated:false};
      }
      return f.command(op, {grant, ...fields});
    }],
    [HIDE, async off => { page.shown = !off; }],
    [BUTTON, async () => {
      const {left, top, width, height} = page.button, x = left + width / 2, y = top + height / 2;
      const under = page.document.elementsFromPoint(x, y);
      return {x, y, width, height, onTop:under[0] === page.host, next:under.find(e => e !== page.host) === page.el ? target : null};
    }],
    [PLACE, async ({id, x, y}) => { target = id; page.box = {left:x - 6 + miss, top:y - 4, width:12, height:8}; }],
    [SEEN, async () => { const out = {clicks, text}; clicks = text = ""; return out; }],
    ["tab => TrustyCancel.blocked(tab)", async tab => f.ctx.TrustyCancel.blocked(tab)]]);
  const run = (script, arg) => scripts.get(script)(arg);
  return underButton({run, tab:7, document:"doc-7"});
}

test("the check passes on the shipped extension and fails without each look past the marks", async () => {
  await check();
  await assert.rejects(check({miss:40}), {name:"AssertionError", message:/not under the button/});
  const pages = await readFile(new URL("../../extension/pages.js", import.meta.url), "utf8");
  // pageTarget, pageScriptClick (used only after a refused attach) and pageFocus; then pages_read.js `covered`.
  assert.equal(pages.split(SKIP).length - 1, 3);
  const without = (name, nth) => (file, text) => {
    if (file !== name) return text;
    const parts = text.split(SKIP);
    return parts.reduce((all, part, i) => all + (i === nth ? "own = null" : SKIP) + part);
  };
  for (const [file, nth, step] of [["pages.js", 1, /^click under the marks/], ["pages.js", 3, /^type_at under the marks/],
    ["pages_read.js", 1, /deep-equal|deeply equal/]]) {
    await assert.rejects(check({patch:without(file, nth)}), {name:"AssertionError", message:step}, `${file} ${nth}`);
  }
});
