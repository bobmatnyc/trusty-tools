// The protected field list and what each page tool answers for a field on it (#14496).
// Run: node --test crates/trusty-browser/tests/js/protected_fields.test.mjs
// The shipped functions run over a small fake document; test_secret_fields_live.py has the real-Chromium case.
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {codeFixture, connectGrant, plain} from "./fixture.mjs";

const FILES = ["pages_read.js", "pages.js", "pages_text.js"];
const [readJs, pagesJs, textJs] = await Promise.all(FILES.map(name =>
  readFile(new URL("../../extension/" + name, import.meta.url), "utf8")));
const TOKENS = ["current-password", "new-password", "one-time-code",
  "cc-number", "cc-csc", "cc-exp", "cc-exp-month", "cc-exp-year"];
// As written on a page: alone, and among other tokens in mixed case.
const PROTECTED = TOKENS.flatMap(t => [t, "section-x billing " + t.toUpperCase()]);
const PLAIN = ["cc-name", "cc-type", "cc-number-hint", "billing", "off", ""];

// A document of `specs`, each {tag, name, autocomplete, value, ...}; returns the page functions and the elements.
function page(specs, bodyText = "") {
  const css = {visibility:"visible", opacity:"1", clip:"auto", clipPath:"none", cursor:"auto", position:"static",
    overflowX:"visible", overflowY:"visible", display:"block"};
  const view = {getComputedStyle:() => css, frameElement:null, innerWidth:800, innerHeight:600};
  const doc = {nodeType:9, defaultView:view, title:"T", activeElement:null, body:{innerText:bodyText, contains:() => true}};
  class Event { constructor(type, init) { Object.assign(this, init, {type}); } }
  class Field {
    constructor({tag = "input", name = null, type = null, autocomplete = null, value = "", text = "", options, editable = false, inside = null}) {
      Object.assign(this, {nodeType:1, localName:tag, isConnected:true, ownerDocument:doc, shadowRoot:null, labels:[],
        innerText:text, textContent:text, isContentEditable:editable, childNodes:[], events:[], held:value,
        type:type ?? "text", maxLength:-1, inside, multiple:false, size:0, disabled:false, parentElement:null,
        attrs:{"aria-label":name, type, autocomplete}});
      if (options) this.options = options.map((o, index) => ({value:o, label:o, index, disabled:false, matches:() => false,
        get selected() { return field.value === o; }}));
      const field = this;
    }
    get value() { return this.held; }
    set value(v) { this.held = v; }
    set selectedIndex(i) { this.held = this.options[i].value; }
    getAttribute(name) { return this.attrs[name] ?? null; }
    hasAttribute(name) { return this.attrs[name] != null; }
    getRootNode() { return doc; }
    getClientRects() { return [{}]; }
    getBoundingClientRect() { return {left:0, right:9, top:0, bottom:9, width:9, height:9}; }
    // Only the reported-element selector matches; no field is disabled, draggable or a container.
    matches(selector) { return selector.startsWith("a[href]"); }
    closest(selector) { return selector !== "select" ? null : this.localName === "select" ? this : this.inside; }
    contains(node) { return node === this; }
    focus() { doc.activeElement = this; }
    dispatchEvent(event) { this.events.push(event.type); return this.onevent?.(event) !== false; }
  }
  const els = specs.map(spec => new Field(spec));
  for (const [i, spec] of specs.entries()) if (spec.within !== undefined) els[i].inside = els[spec.within];
  doc.querySelectorAll = () => els;
  // The probe input of pageKeys native: it takes any value and finds it valid.
  doc.createElement = () => ({setAttribute() {}, value:"", validity:{}});
  const timer = {setTimeout, clearTimeout, queueMicrotask};
  const ctx = vm.createContext({document:doc, location:{origin:"https://a.test", href:"https://a.test/"}, innerWidth:800,
    innerHeight:600, TextEncoder, WeakRef, crypto:globalThis.crypto, HTMLInputElement:Field, Event, InputEvent:Event,
    KeyboardEvent:Event, ...timer});
  for (const source of [readJs, textJs]) vm.runInContext(source, ctx);
  // pages.js loads its other files only where importScripts exists.
  vm.runInContext(pagesJs, ctx);
  const read = (options = {}) => plain(ctx.TrustyPageRead.pageRead(512, options));
  const refs = read().elements.map(e => e.ref);
  return {ctx, els, refs, read, find:terms => plain(ctx.TrustyPageRead.pageFind(terms)), pages:ctx.TrustyPages,
    text:ctx.TrustyPageText};
}

test("the three protected field lists are the same", () => {
  for (const [i, source] of [readJs, pagesJs, textJs].entries()) {
    const lists = [...source.matchAll(/const SECRET = (\[[^\]]*\]);/g)].map(m => JSON.parse(m[1]));
    assert.deepEqual(lists, [TOKENS], FILES[i]);
  }
});

test("page_read omits the value of a protected field, in a child frame too", () => {
  const p = page([...PROTECTED, ...PLAIN].map((autocomplete, i) => ({name:"f" + i, autocomplete, value:"held-" + i})));
  for (const options of [{}, {frame:true}]) {
    const {elements} = p.read(options);
    for (const [i, token] of PROTECTED.entries()) assert.equal("value" in elements[i], false, token);
    for (const [n, token] of PLAIN.entries()) {
      const i = PROTECTED.length + n;
      assert.equal(elements[i].value, "held-" + i, token);
    }
  }
});

test("page_read lists the options of a protected select and marks none selected", () => {
  const spec = {tag:"select", options:["m-01", "m-04"], value:"m-04", text:"m-01\nm-04"};
  const p = page([{...spec, name:"month", autocomplete:"cc-exp-month"}, {...spec, name:"brand", autocomplete:"cc-type"}],
    "m-01\nm-04\nMarker m-04 stays");
  const {elements:[month, brand], text} = p.read({include_text:true});
  assert.deepEqual(month.options, [{value:"m-01", label:"m-01"}, {value:"m-04", label:"m-04"}]);
  assert.equal("value" in month, false);
  assert.equal(brand.value, "m-04");
  assert.deepEqual(brand.options[1], {value:"m-04", label:"m-04", selected:true});
  // The page's own text is kept whole.
  assert.match(text, /Marker m-04 stays/);
});

test("page_find matches no protected content and names nothing by it", () => {
  const p = page([
    {tag:"div", editable:true, autocomplete:"cc-number", text:"held-editor"},
    {tag:"select", autocomplete:"cc-exp-year", options:["y-30", "y-31"], value:"y-31", text:"y-30\ny-31"},
    {tag:"button", text:"y-31", within:1},
    {tag:"button", text:"Pay"},
    {tag:"input", name:"csc", autocomplete:"cc-csc", value:"held-csc"},
  ]);
  for (const terms of [{name:"held"}, {text:"held"}, {name:"y-31"}, {text:"y-31"}]) {
    assert.deepEqual(p.find(terms).matches, [], JSON.stringify(terms));
  }
  assert.equal(p.find({name:"Pay"}).matches.length, 1);
  assert.equal("value" in p.find({name:"csc"}).matches[0], false);
});

test("page_type types into a protected field and returns none of its text", async () => {
  // The page refuses the second character, so the reply is TextDropped with what was entered.
  const type = autocomplete => {
    const p = page([{name:"f", autocomplete}]);
    p.els[0].onevent = e => e.type !== "beforeinput" || e.data !== "b";
    Object.defineProperty(p.els[0], "selectionStart", {get() { return this.held.length; }});
    Object.defineProperty(p.els[0], "selectionEnd", {get() { return this.held.length; }});
    p.els[0].setSelectionRange = () => {};
    return {reply:plain(p.pages.pageType(p.refs[0], "ab")), held:p.els[0].held};
  };
  const dropped = entered => ({reply:{error:"TextDropped", typed:2, accepted:1, entered}, held:"a"});
  for (const token of PROTECTED) assert.deepEqual(type(token), dropped(""), token);
  for (const token of PLAIN) assert.deepEqual(type(token), dropped("a"), token);
  // A value field: the reply says `secret`, not the value.
  for (const [token, want] of [["cc-exp", {secret:true}], ["cc-name", {value:"2031-04"}]]) {
    const p = page([{name:"f", type:"month", autocomplete:token}]);
    assert.deepEqual(plain(await p.pages.pageType(p.refs[0], "2031-04")), {ok:true, native:true, ...want}, token);
    assert.equal(p.els[0].held, "2031-04");
  }
});

test("page_replace_text refuses a protected editor", async () => {
  const replace = autocomplete => {
    const p = page([{tag:"div", name:"e", editable:true, autocomplete, text:"held"}]);
    return p.text.pageReplaceText(p.refs[0], "held", "x");
  };
  for (const token of PROTECTED) assert.deepEqual(plain(await replace(token)), {error:"NotTypable"}, token);
  // The fake editor has no text nodes, so a plain one is searched and nothing is found.
  for (const token of PLAIN) assert.deepEqual(plain(await replace(token)), {error:"TextNotFound", matches:0}, token);
});

test("page_select answers a protected select like a protected value field", async () => {
  const select = (autocomplete, value) => {
    const p = page([{tag:"select", name:"s", autocomplete, options:["m-01", "m-04"], value:"m-04"}]);
    return {reply:plain(p.pages.pageSelect(p.refs[0], value)), held:p.els[0].held, events:p.els[0].events};
  };
  for (const token of PROTECTED) {
    assert.deepEqual(select(token, "m-04"), {reply:{ok:true, secret:true}, held:"m-04", events:[]}, token);
    assert.deepEqual(select(token, "m-01"), {reply:{ok:true, secret:true}, held:"m-01", events:["input", "change"]}, token);
    assert.deepEqual(select(token, "m-99").reply, {error:"NoSuchOption"});
  }
  assert.deepEqual(select("cc-type", "m-04").reply, {ok:true, changed:false, value:"m-04"});
  assert.deepEqual(select("cc-type", "m-01").reply, {ok:true, changed:true, value:"m-01"});
  // The worker's reply has the shape of a protected value field's, even when the page sent more.
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  f.tabs.get(7).byFunc = {pageSelect:{ok:true, secret:true, changed:true, value:"stray"}};
  const {result} = await f.command("page_select", {grant, tab:7, document:"doc-7", ref:"1.0", value:"m-01"});
  assert.deepEqual(result, {document:"doc-7", value:null});
});
