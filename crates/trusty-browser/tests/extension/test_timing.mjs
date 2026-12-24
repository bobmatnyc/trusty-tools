// #13486: page_timing against real Chromium, the shipped extension and the neutral fixture page.
// Why: the fake-Chrome tests (tests/js/timing.test.mjs) cannot show that the injected observer reads the page's
//   own performance entries from the extension's isolated world, nor what Chromium records for a tab that
//   loaded in the background.
// What: opens tests/fixtures/timing/neutral.html in a background tab and in a foreground tab and runs
//   page_timing through TrustyPages.commands, as the native port drives it, with focus_emulation true and false.
//   A foreground load is drawn: paint, LCP (the `p`) and the one layout shift are present. A background load
//   answers drawn false with background_load and lcp null in both modes. No run leaves the debugger attached or activates a tab.
// Run: node --test crates/trusty-browser/tests/extension/test_timing.mjs
// Test: `page_timing reads a drawn foreground load and flags a background load`.
import assert from "node:assert/strict";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("../fixtures/timing/neutral.html", import.meta.url));
const ALL = ["navigation", "paint", "lcp", "interaction", "layout_shift"];

// Opens `url` in a foreground tab and waits for it to load and sit two seconds (the layout shift lands
// 1200 ms after load, #14118).
const FRONT = `async url => {
  const tab = await chrome.tabs.create({url, active:true});
  for (let i = 0; i < 100 && (await chrome.tabs.get(tab.id)).status !== "complete"; i++) {
    await new Promise(done => setTimeout(done, 100));
  }
  await new Promise(done => setTimeout(done, 2000));
  return {tab:tab.id};
}`;

// One page_timing on `tab` with `focus_emulation`; then whether the debugger is still attached to it and
// which tabs are active.
const TIME = `async ({tab, focus}) => {
  const [probe] = await chrome.scripting.executeScript({target:{tabId:tab, frameIds:[0]}, func:() => 0});
  const ask = {id:1, op:"page_timing", email:"qa@example.org", grant:"g", tab, document:probe.documentId,
    kinds:${JSON.stringify(ALL)}, window_ms:500, max_entries:50, focus_emulation:focus};
  let reply;
  try { reply = await __qa.command(ask); } catch (error) { reply = __qa.failure(ask, error); }
  const targets = await chrome.debugger.getTargets();
  const attached = targets.some(t => t.tabId === tab && t.attached);
  const active = (await chrome.tabs.query({active:true})).map(t => t.id);
  return {reply, attached, active};
}`;

test("page_timing reads a drawn foreground load and flags a background load", {timeout:90000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const back = await run(OPEN, url);
    assert.equal(back.visibility, "hidden", "the harness could not open a background tab");
    const front = await run(FRONT, url);
    const runs = {};
    for (const [name, tab] of [["background", back.tab], ["foreground", front.tab]]) {
      for (const focus of [true, false]) {
        const seen = await run(TIME, {tab, focus});
        runs[`${name} focus_emulation:${focus}`] = seen;
        assert.equal(seen.reply.ok, true, JSON.stringify(seen.reply));
        assert.equal(seen.attached, false, "the debugger stayed attached");
        assert.ok(!seen.active.includes(back.tab), "the background tab was activated");
        const result = seen.reply.result;
        assert.equal(result.page, new URL(url).origin + "/", JSON.stringify(result));
        assert.equal(result.stopped, null);
        assert.ok(result.navigation && result.navigation.type === "navigate", JSON.stringify(result));
      }
    }
    for (const focus of [true, false]) {
      const background = runs[`background focus_emulation:${focus}`].reply.result;
      assert.equal(background.drawn, false, JSON.stringify(background));
      assert.equal(background.drawn_reason, "background_load");
      assert.equal(background.lcp, null);
      const foreground = runs[`foreground focus_emulation:${focus}`].reply.result;
      assert.equal(foreground.drawn, true, JSON.stringify(foreground));
      assert.ok(foreground.paint?.first_contentful_paint_ms > 0, JSON.stringify(foreground));
      assert.equal(foreground.lcp?.element, "p", JSON.stringify(foreground));
      assert.ok(foreground.layout_shift?.count >= 1, JSON.stringify(foreground));
    }
    // The measured values, for the DOC-97 5.7 comparison of the two modes.
    t.diagnostic(JSON.stringify(Object.fromEntries(Object.entries(runs).map(([k, v]) => [k, v.reply.result]))));
  }));
