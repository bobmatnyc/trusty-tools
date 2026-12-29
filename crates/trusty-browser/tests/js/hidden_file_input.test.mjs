// A hidden <input type=file> is listed with a ref that only page_upload takes (#14652).
// Run: node --test crates/trusty-browser/tests/js/hidden_file_input.test.mjs
// The shipped functions run over a small fake document; tests/extension/test_hidden_file_input.py has the
// real-Chromium cases.
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {codeFixture, connectGrant, plain} from "./fixture.mjs";

const [readJs, pagesJs] = await Promise.all(["pages_read.js", "pages.js"].map(name =>
  readFile(new URL("../../extension/" + name, import.meta.url), "utf8")));
const BOX = {left:10, right:110, top:10, bottom:30, width:100, height:20};
const NONE = {left:0, right:0, top:0, bottom:0, width:0, height:0};
const CSS = {visibility:"visible", opacity:"1", clip:"auto", clipPath:"none", cursor:"auto", position:"static",
  overflowX:"visible", overflowY:"visible", paddingLeft:"0", paddingTop:"0"};

// A document of `specs`: {tag, type, name, state, at, disabled, multiple, shadow, frame}. `state` is "display",
// "visibility" or "size", as a browser reports such an element; `shadow` and `frame` hold a nested list.
function page(specs) {
  const css = el => ({...CSS, visibility:el.state === "visibility" ? "hidden" : "visible"});
  const view = {getComputedStyle:css, frameElement:null, innerWidth:800, innerHeight:600};
  const els = [];
  class Event { constructor(type, init) { Object.assign(this, init, {type}); } }
  class El {
    constructor(spec, root, doc) {
      Object.assign(this, {tag:"input", type:null, name:"", state:null, at:BOX, disabled:false, multiple:false}, spec);
      Object.assign(this, {nodeType:1, localName:this.tag, isConnected:true, ownerDocument:doc, root, labels:[],
        innerText:"", textContent:"", isContentEditable:false, events:[], files:[], parentElement:null, shadowRoot:null,
        attrs:{"aria-label":this.name, type:this.type}, form:{elements:[], requestSubmit:() => { this.submitted = true; }}});
      els.push(this);
      if (spec.shadow) this.shadowRoot = tree(spec.shadow, {host:this}, doc);
      if (spec.frame) {
        const inner = {nodeType:9, defaultView:{...view, frameElement:this}};
        this.contentDocument = tree(spec.frame, inner, inner);
      }
    }
    getAttribute(name) { return this.attrs[name] ?? null; }
    hasAttribute(name) { return this.attrs[name] != null; }
    getRootNode() { return this.root; }
    getClientRects() { return this.state === "display" ? [] : [this.getBoundingClientRect()]; }
    getBoundingClientRect() {
      return this.state === "display" ? NONE : this.state === "size" ? {...this.at, right:10, bottom:10, width:0, height:0}
        : this.at;
    }
    // Of the selectors asked, only the reported-element one matches, and never an input[type=hidden].
    matches(selector) { return selector.startsWith("a[href]") && this.type !== "hidden" && this.tag !== "div" && this.tag !== "iframe"; }
    closest() { return null; }
    querySelectorAll() { return []; }
    contains(node) { return node === this; }
    scrollIntoView() {}
    focus() {}
    dispatchEvent(event) { this.events.push(event.type); return true; }
  }
  function tree(list, root, doc) {
    const own = list.map(spec => new El(spec, root, doc));
    root.querySelectorAll = () => own;
    root.elementFromPoint = (x, y) => own.find(el => !el.state && x > el.at.left && x < el.at.right && y > el.at.top &&
      y < el.at.bottom) ?? doc.body;
    return root;
  }
  const doc = {nodeType:9, defaultView:view, title:"T", activeElement:null, body:{innerText:"", contains:() => true}};
  view.document = doc;
  tree(specs, doc, doc);
  class DataTransfer { constructor() { this.files = []; this.items = {add:file => this.files.push(file)}; } }
  class File { constructor(parts, name, init) { Object.assign(this, {parts, name}, init); } }
  const ctx = vm.createContext({document:doc, location:{origin:"https://a.test", href:"https://a.test/"},
    innerWidth:800, innerHeight:600, TextEncoder, WeakRef, crypto:globalThis.crypto, atob, DataTransfer, File, Event,
    MouseEvent:Event, PointerEvent:Event, KeyboardEvent:Event, DragEvent:Event, InputEvent:Event});
  for (const source of [readJs, pagesJs]) vm.runInContext(source, ctx);
  const by = name => els.find(el => el.name === name);
  return {by, read:(options = {}) => plain(ctx.TrustyPageRead.pageRead(512, options)),
    find:terms => plain(ctx.TrustyPageRead.pageFind(terms)), pages:ctx.TrustyPages};
}
const names = list => list.map(e => e.name);
const file = (name, state, more = {}) => ({type:"file", name, state, ...more});
const REASONS = ["display", "visibility", "size"];

test("page_read and page_find list a hidden file input with its reason", () => {
  const p = page([{tag:"button", name:"Upload"}, ...REASONS.map(state => file("in-" + state, state)), file("shown", null)]);
  const {elements, truncated} = p.read();
  assert.deepEqual(names(elements), ["Upload", "in-display", "in-visibility", "in-size", "shown"]);
  assert.equal(truncated, false);
  for (const state of REASONS) {
    const entry = elements.find(e => e.name === "in-" + state);
    assert.deepEqual([entry.type, entry.hidden, entry.files, "covered" in entry], ["file", state, [], false], state);
    const {matches} = p.find({name:"in-" + state});
    assert.deepEqual(matches.map(m => [m.ref, m.hidden]), [[entry.ref, state]], state);
  }
  assert.equal("hidden" in elements.at(-1), false);
});

test("a hidden file input in an open shadow root and in a same-origin frame is listed", () => {
  const p = page([{tag:"div", name:"host", shadow:[file("in shadow", "display")]},
    {tag:"iframe", name:"frame", frame:[file("in frame", "display")]}]);
  assert.deepEqual(p.read().elements.map(e => [e.name, e.within, e.hidden]),
    [["in shadow", "shadow", "display"], ["in frame", "iframe", "display"]]);
  assert.deepEqual(names(p.find({role:"textbox"}).matches), ["in shadow", "in frame"]);
});

test("no other hidden element is listed", () => {
  const p = page([{type:"hidden", name:"token"}, {type:"hidden", name:"token2", state:"display"},
    ...["display", "visibility"].flatMap(state => [{tag:"button", name:"b", state}, {type:"text", name:"t", state},
      {type:"checkbox", name:"c", state}, {tag:"select", name:"s", state}])]);
  assert.deepEqual(p.read().elements, []);
  assert.deepEqual(p.find({text:""}).matches, []);
  assert.deepEqual(p.find({name:"t"}).matches, []);
});

test("a file input that is not shown gives way to every shown element at a bound", () => {
  const FAR = {left:10, right:110, top:5000, bottom:5020, width:100, height:20};
  const p = page([file("hidden one", "display"), {type:"text", name:"near"}, {type:"text", name:"far", at:FAR}]);
  assert.deepEqual(names(p.read().elements), ["hidden one", "near", "far"]);
  assert.deepEqual(names(p.read({viewport_only:true}).elements), ["near"]);
  assert.deepEqual(names(p.read({viewport_only:true, frame:true}).elements), ["near", "far"]);
  assert.deepEqual(names(p.find({role:"textbox"}).matches), ["near", "far", "hidden one"]);
  const cut = p.find({role:"textbox", limit:2});
  assert.deepEqual([names(cut.matches), cut.truncated], [["near", "far"], true]);
  // One byte short of the whole result: the hidden one goes, the far one stays.
  const whole = new TextEncoder().encode(JSON.stringify(p.read())).length;
  const short = p.read({max_chars:whole - 1});
  assert.deepEqual([names(short.elements), short.truncated], [["near", "far"], true]);
  const crowd = page([file("hidden one", "display"), ...Array.from({length:500}, (_, i) => ({type:"text", name:"n" + i}))]);
  const full = crowd.read();
  assert.deepEqual([full.elements.length, full.elements[0].name, full.truncated], [500, "n0", true]);
  // The element itself as the scope is listed, as a shown one is.
  const ref = p.read().elements[0].ref;
  assert.deepEqual(names(p.read({scope_ref:ref}).elements), ["hidden one"]);
});

test("page_upload sets the files of a hidden file input and fires input and change", () => {
  const p = page([{tag:"button", name:"Upload"}, ...REASONS.map(state => file(state, state)),
    file("off", "display", {disabled:true})]);
  const refs = Object.fromEntries(p.read().elements.map(e => [e.name, e.ref]));
  const one = [{name:"a.txt", type:"text/plain", data:btoa("hi")}];
  for (const state of REASONS) {
    assert.deepEqual(plain(p.pages.pageSetFiles(refs[state], one)), {ok:true}, state);
    assert.deepEqual(p.by(state).files.map(f => f.name), ["a.txt"]);
    assert.deepEqual(p.by(state).events, ["input", "change"]);
    assert.deepEqual(p.read().elements.find(e => e.name === state).files, ["a.txt"]);
  }
  // As for a shown one: a second file needs `multiple`, and a disabled input is refused.
  assert.equal(p.pages.pageSetFiles(refs.display, [...one, ...one]).error, "NotEditable");
  assert.equal(p.read().elements.find(e => e.name === "off").disabled, true);
  assert.equal(p.pages.pageSetFiles(refs.off, one).error, "NotEditable");
  assert.deepEqual(p.by("off").events, []);
});

test("click, type, press, hover and drag refuse a hidden file input and fire nothing", () => {
  const p = page([...REASONS.map(state => file(state, state)), {tag:"button", name:"Upload"}, file("shown", null)]);
  const refs = Object.fromEntries(p.read().elements.map(e => [e.name, e.ref]));
  // A ref kept from the time the input was shown is refused as well.
  p.by("shown").state = "display";
  for (const name of [...REASONS, "shown"]) {
    const ref = refs[name];
    const got = {click:p.pages.pageTarget(ref), type:p.pages.pageType(ref, "x"), enter:p.pages.pagePress(ref, "Enter", []),
      space:p.pages.pagePress(ref, "Space", []), hover:p.pages.pageHover(ref), from:p.pages.pageDrag(ref, refs.Upload),
      onto:p.pages.pageDrag(refs.Upload, ref)};
    assert.deepEqual(Object.fromEntries(Object.entries(got).map(([k, r]) => [k, r.error])), {click:"Obscured",
      type:"NotEditable", enter:"Obscured", space:"Obscured", hover:"Obscured", from:"Obscured", onto:"Obscured"}, name);
    assert.deepEqual([p.by(name).events, p.by(name).submitted], [[], undefined], name);
  }
  assert.deepEqual(p.by("Upload").events, []);
});

test("press and hover still act on a shown file input and on another element that was hidden after the read", () => {
  const p = page([file("shown", null), {tag:"button", name:"b"}]);
  const refs = Object.fromEntries(p.read().elements.map(e => [e.name, e.ref]));
  p.by("b").state = "display";
  for (const name of ["shown", "b"]) {
    assert.equal(p.pages.pageHover(refs[name]).ok, true, name);
    assert.equal(p.pages.pagePress(refs[name], "Escape", []).ok, true, name);
    assert.ok(p.by(name).events.includes("keydown"), name);
  }
});

// The page function's refusal reaches the agent by name, not as an OutcomeUnknown.
test("the worker answers Obscured for a press, hover or drag the page refused", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  f.tabs.get(7).result = {error:"Obscured"};
  const base = {grant, tab:7, document:"doc-7", ref:"1.0"};
  for (const [op, more] of [["page_press", {key:"Enter", modifiers:[]}], ["page_hover", {}], ["page_drag", {target:"1.1"}]]) {
    const r = await f.command(op, {...base, ...more});
    assert.deepEqual([r.ok, r.error, r.tab], [false, "Obscured", 7], op + " " + JSON.stringify(r));
  }
});
