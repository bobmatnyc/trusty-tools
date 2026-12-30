// The worker's part of page_read's `text_omitted` field (#14810): which frames are hidden or were never entered, the
// sum over the documents read, and the cut that keeps the reply in its bound.
// Run: node --test crates/trusty-browser/tests/js/text_omitted.test.mjs
// tests/extension/test_read_text_roots.py and test_read_text_frames.py have the real-Chromium cases.
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {plain} from "./fixture.mjs";

const files = ["pages_read.js", "cancel.js", "emulation.js", "pages_frames.js", "timing.js", "pages.js"];
const sources = await Promise.all(files.map(f => readFile(new URL("../../extension/" + f, import.meta.url), "utf8")));
const TOP = "https://a.test", CHILD = "https://b.test", GONE = "https://c.test", MAIL = "qa@example.org";
const omitted = (closed_shadow, hidden_frame, unreadable_frame) => Object.entries({closed_shadow, hidden_frame,
  unreadable_frame}).filter(([, count]) => count).map(([kind, count]) => ({kind, count}));

// A worker over documents `docs`: {id, origin, frames (pageFrames fields), text, text_omitted}.
function worker(docs) {
  const asked = [], bare = {addListener() {}, removeListener() {}};
  const chrome = {
    permissions:{contains:async () => true},
    tabs:{get:async id => ({id, status:"complete", active:true, windowId:1}), query:async () => [], onUpdated:bare, onRemoved:bare},
    windows:{get:async () => ({state:"normal", focused:true})},
    scripting:{executeScript:async ({target, func, args = []}) => {
      const hit = docs.filter(d => target.allFrames || target.frameIds?.includes(d.id) || target.documentIds?.includes("D" + d.id));
      return hit.map(d => {
        const at = {origin:d.origin, url:d.origin + "/"};
        if (func.name === "pageFrames") return {frameId:d.id, documentId:"D" + d.id, result:{...at, root:true, children:[], ...d.frames}};
        if (func.name === "pageProbe") return {frameId:d.id, documentId:"D" + d.id, result:[d.origin, "T", at.url]};
        asked.push([d.id, args[2].include_text]);
        const {text = "", text_omitted:list} = args[2].include_text ? d : {};
        return {frameId:d.id, documentId:"D" + d.id, result:{...at, title:"T", text, truncated:false,
          elements:[{ref:"1.0", tag:"button", role:"button", name:"B"}], ...(list ? {text_omitted:list} : {})}};
      });
    }},
  };
  const ctx = vm.createContext({chrome, URL, TextEncoder, setTimeout, clearTimeout, crypto:globalThis.crypto, console, queueMicrotask, AbortController});
  for (const source of sources) vm.runInContext(source, ctx);
  const cmds = ctx.TrustyPages.commands({identity:async () => MAIL, grant:async () => ({scope:"profile"}), ended:async () => {},
    remember:async () => {}, originOf:async () => null});
  const read = async (fields = {}) => plain(await cmds.command({id:1, op:"page_read", email:MAIL, grant:"g", tab:7, document:null,
    scope_ref:null, max_chars:50000, viewport_only:false, include_text:true, attributes:false, ...fields})).result;
  return {read, asked};
}

test("a reply that left nothing out has no text_omitted field", async () => {
  const r = await worker([{id:0, origin:TOP, text:"TOP"}]).read();
  assert.deepEqual(Object.keys(r), ["document", "origin", "url", "title", "text", "elements", "truncated"]);
});

test("the counts of every document read are summed, and a frame that was read is not counted", async () => {
  const frames = {path:"", unread:[{key:"0", origin:CHILD}, {key:"1", origin:GONE}, {key:"2", origin:"null"}]};
  const {read} = worker([
    {id:0, origin:TOP, text:"TOP", frames, text_omitted:omitted(1, 1, 3)},
    {id:5, origin:CHILD, text:"CHILD", frames:{path:"0"}, text_omitted:omitted(2, 0, 0)},
  ]);
  const r = await read();
  assert.equal(r.text, "TOP\n\n[frame 5]\nCHILD");
  assert.deepEqual(r.text_omitted, omitted(3, 1, 2));
  assert.equal(r.truncated, false);
  assert.equal("text_omitted" in await read({include_text:false}), false);
});

test("a denied frame stays in denied_frames only", async () => {
  const r = await worker([
    {id:0, origin:TOP, frames:{path:"", unread:[{key:"0", origin:"null"}]}, text_omitted:omitted(0, 0, 1)},
    {id:5, origin:"null", frames:{path:"0"}},
  ]).read();
  assert.deepEqual(r.denied_frames, [{origin:"null", reason:"opaque"}]);
  assert.equal("text_omitted" in r, false);
});

test("a frame below a hidden one is not asked for its text", async () => {
  for (const [top, child, hidden] of [["0", "0", 1], ["0", "0/3", 1], ["0", "01", 0], [CHILD, null, 1], [GONE, null, 0]]) {
    const w = worker([
      {id:0, origin:TOP, text:"TOP", frames:{path:"", hidden:[{key:top, origin:CHILD}]}},
      {id:5, origin:CHILD, text:"CHILD", frames:{path:child}},
    ]);
    const r = await w.read();
    assert.equal(r.text.includes("CHILD"), !hidden, top + " " + child);
    assert.deepEqual(r.text_omitted ?? [], omitted(0, hidden, 0));
    assert.equal(r.elements.length, 2);
    assert.deepEqual(w.asked, [[0, true], [5, !hidden]]);
    const scoped = await w.read({scope_ref:"5:1.0"});
    assert.deepEqual([scoped.text, scoped.text_omitted ?? []], [hidden ? "" : "CHILD", omitted(0, hidden, 0)]);
    assert.equal(r.frames.some(f => "hidden" in f), false);
  }
});

test("a cut keeps as much text as fits, in bytes", async () => {
  const r = await worker([
    {id:0, origin:TOP, text:"é\n".repeat(400), text_omitted:omitted(1, 0, 0), frames:{path:""}},
    {id:5, origin:CHILD, text:"é\n".repeat(400), frames:{path:"0"}},
  ]).read({max_chars:1500});
  const size = new TextEncoder().encode(JSON.stringify(r)).length;
  assert.ok(size <= 1500 && size > 1490, String(size));
  assert.equal(r.truncated, true);
  assert.deepEqual(r.text_omitted, omitted(1, 0, 0));
});
