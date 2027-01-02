// The worker's part of page_read's `text_omitted` field (#14810): which frames are hidden or were never entered, the
// sum over the documents read, the marker value (#14812), and the cut that keeps the reply in its bound.
// Run: node --test crates/trusty-browser/tests/js/text_omitted.test.mjs
// tests/extension/test_read_text_roots.py and test_read_text_frames.py have the real-Chromium cases.
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {plain} from "./fixture.mjs";

const files = ["pages_read.js", "cancel.js", "emulation.js", "pages_frames.js", "timing.js", "pages_pin.js", "pages.js"];
const sources = await Promise.all(files.map(f => readFile(new URL("../../extension/" + f, import.meta.url), "utf8")));
const TOP = "https://a.test", CHILD = "https://b.test", GONE = "https://c.test", MAIL = "qa@example.org";
const omitted = (closed_shadow, hidden_frame, unreadable_frame, unplaced_frame = 0, offscreen_text = 0) => Object.entries({
  closed_shadow, hidden_frame, offscreen_text, unplaced_frame, unreadable_frame}).filter(([, count]) => count).map(([kind, count]) => ({kind, count}));

// The pageFrames record of one frame element: at `place`, with `more` fields.
const at = (place, more = {}) => ({place, boxed:true, shown:true, origin:CHILD, unread:true, ...more});
// A worker over documents `docs`: {id, origin, frames (pageFrames fields), text, text_omitted}.
// `broken.lookup` makes the lookup of the frames fail.
function worker(docs, broken = {}) {
  const asked = [], marks = new Set(), bare = {addListener() {}, removeListener() {}};
  const chrome = {
    permissions:{contains:async () => true},
    tabs:{get:async id => ({id, status:"complete", active:true, windowId:1}), query:async () => [], onUpdated:bare, onRemoved:bare},
    windows:{get:async () => ({state:"normal", focused:true})},
    scripting:{executeScript:async ({target, func, args = []}) => {
      if (broken.lookup && func.name === "pageFrames") throw new Error("no lookup");
      const hit = docs.filter(d => target.allFrames || target.frameIds?.includes(d.id) || target.documentIds?.includes("D" + d.id));
      return hit.map(d => {
        const base = {origin:d.origin, url:d.origin + "/"};
        if (func.name === "pageFrames") return {frameId:d.id, documentId:"D" + d.id, result:{...base, root:true, children:[], drawn:true, objects:0, ...d.frames}};
        if (func.name === "pageProbe") return {frameId:d.id, documentId:"D" + d.id, result:[d.origin, "T", base.url]};
        asked.push([d.id, args[2].include_text]);
        marks.add(args[2].mark);
        const {text = "", text_omitted:list} = args[2].include_text ? d : {};
        return {frameId:d.id, documentId:"D" + d.id, result:{...base, title:"T", text, truncated:false,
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
  return {read, asked, marks};
}

test("a reply that left nothing out has no text_omitted field", async () => {
  const r = await worker([{id:0, origin:TOP, text:"TOP"}]).read();
  assert.deepEqual(Object.keys(r), ["document", "origin", "url", "title", "text", "elements", "truncated", "text_marker"]);
});

test("the counts of every document read are summed, and a frame that was read is not counted", async () => {
  const frames = {place:"", frames:[at("0"), at("1", {origin:GONE}), at("2", {origin:null})]};
  const w = worker([
    {id:0, origin:TOP, text:"TOP", frames, text_omitted:omitted(1, 1, 3, 0, 4)},
    {id:5, origin:CHILD, text:"CHILD", frames:{place:"0", frames:[]}, text_omitted:omitted(2, 0, 0, 0, 1)},
  ]);
  const r = await w.read();
  assert.match(r.text_marker, /^[0-9a-f]{10}$/);
  assert.deepEqual([...w.marks], [r.text_marker]);
  assert.equal(r.text, `TOP\n\n${r.text_marker} [frame 5]\nCHILD`);
  assert.deepEqual(r.text_omitted, omitted(3, 1, 2, 0, 5));
  assert.equal(r.truncated, false);
  const bare = await w.read({include_text:false});
  assert.equal("text_omitted" in bare || "text_marker" in bare, false);
});

test("a denied frame stays in denied_frames only", async () => {
  const r = await worker([
    {id:0, origin:TOP, frames:{place:"", frames:[at("0", {origin:null})]}, text_omitted:omitted(0, 0, 1)},
    {id:5, origin:"null", frames:{place:"0", frames:[]}},
  ]).read();
  assert.deepEqual(r.denied_frames, [{origin:"null", reason:"opaque"}]);
  assert.equal("text_omitted" in r, false);
});

test("a shown object is counted whatever other frames the page has", async () => {
  const r = await worker([
    {id:0, origin:TOP, frames:{place:"", frames:[at("0"), at("1", {unread:false})], objects:1}, text_omitted:omitted(0, 0, 2)},
    {id:5, origin:CHILD, frames:{place:"0", frames:[]}},
  ]).read();
  assert.deepEqual(r.text_omitted, omitted(0, 0, 1));
});

// #14812: the frame's own place, the records of the top document, the outcome.
const HID = {shown:false}, NONE = {shown:false, boxed:false};
test("a frame's text is asked for only when every frame it can be is shown", async () => {
  for (const [place, records, outcome, drawn = true] of [
    ["0", [at("0")], "shown"],
    ["0", [at("0", HID)], "hidden"],
    ["0/3", [at("0", HID), at("0/3")], "hidden"],
    ["0/3", [at("0")], "shown"],               // The frame between was not looked into: only the known step decides.
    ["0/3", [at("0")], "hidden", false],
    ["0/3", [at("0", HID)], "hidden"],
    ["0/3/1", [at("0")], "shown"],
    ["?/0", [at("?"), at("?", HID)], "unplaced"],
    ["?", [at("?"), at("?")], "shown"],
    ["?", [at("?", HID), at("?", HID)], "hidden"],
    ["?", [at("?"), at("?", HID)], "unplaced"],
    ["?", [at("?"), at("?", NONE)], "shown"],
    ["?", [at("?"), at("?", NONE)], "hidden", false],
    ["?", [at("0")], "unplaced"],              // No record.
    ["", [at("0")], "unplaced"],               // Only the top document has this place.
    [undefined, [at("0")], "unplaced"],
    // Of the two frames at "?", one was not looked into, and this may be a frame in it.
    ["?/0", [at("?"), at("?"), at("?/0")], "shown"],
    ["?/0", [at("?"), at("?"), at("?/0", HID)], "unplaced"],
    ["?/0", [at("?"), at("?"), at("?/0", NONE)], "shown"],
  ]) {
    const w = worker([
      {id:0, origin:TOP, text:"TOP", frames:{place:"", frames:records.map(f => ({...f, unread:false}))}},
      {id:5, origin:CHILD, text:"CHILD", frames:{place, frames:[], drawn}},
    ]);
    const label = JSON.stringify([place, records]), shown = outcome === "shown";
    const want = outcome === "hidden" ? omitted(0, 1, 0) : shown ? [] : omitted(0, 0, 0, 1);
    const r = await w.read();
    assert.equal(r.text.includes("CHILD"), shown, label);
    assert.deepEqual(r.text_omitted ?? [], want, label);
    assert.equal(r.elements.length, 2);
    assert.deepEqual(w.asked, [[0, true], [5, shown]], label);
    const scoped = await w.read({scope_ref:"5:1.0"});
    assert.deepEqual([scoped.text, scoped.text_omitted ?? []], [shown ? "CHILD" : "", want], label);
    assert.equal(r.frames.some(f => "state" in f), false);
  }
});

test("a shown and a hidden frame of one place are both withheld, whatever either answers", async () => {
  const docs = [{id:0, origin:TOP, frames:{place:"", frames:[at("?"), at("?", HID)]}},
    {id:5, origin:CHILD, text:"ONE", frames:{place:"?", frames:[]}},
    {id:6, origin:CHILD, text:"TWO", frames:{place:"?", frames:[]}}];
  const r = await worker(docs).read();
  assert.deepEqual([r.text.includes("ONE"), r.text.includes("TWO"), r.text_omitted], [false, false, omitted(0, 0, 0, 2)]);
});

test("a scoped read whose frame lookup fails gives no text and says so", async () => {
  const broken = {}, docs = [{id:0, origin:TOP, frames:{place:"", frames:[at("0")]}},
    {id:5, origin:CHILD, text:"CHILD", frames:{place:"0", frames:[]}}];
  const {read} = worker(docs, broken);
  assert.match((await read()).text, /CHILD/);
  broken.lookup = true;
  const r = await read({scope_ref:"5:1.0"});
  assert.deepEqual([r.text, r.text_omitted, r.truncated], ["", omitted(0, 0, 0, 1), false]);
});

test("a cut keeps as much text as fits, in bytes", async () => {
  const r = await worker([
    {id:0, origin:TOP, text:"é\n".repeat(400), text_omitted:omitted(1, 0, 0), frames:{place:"", frames:[at("0")]}},
    {id:5, origin:CHILD, text:"é\n".repeat(400), frames:{place:"0", frames:[]}},
  ]).read({max_chars:1500});
  const size = new TextEncoder().encode(JSON.stringify(r)).length;
  assert.ok(size <= 1500 && size > 1490, String(size));
  assert.equal(r.truncated, true);
  assert.deepEqual(r.text_omitted, omitted(1, 0, 0));
});
