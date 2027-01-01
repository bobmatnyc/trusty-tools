// #14812: an element's name must not replace a DOM property that the text of a page_read asks for.
// Why: a <form> answers `form.childNodes` with its field of that name, so one such form anywhere ended the whole read.
// What: runs the shipped pages_read.js over a small document whose properties are getters of a prototype, as in a
//   browser; a form holds each named field as a property of its own, which comes first, as the browser's named getter
//   does. A document holds an element named "host" in the same way. test_read_text_roots.py has the same pages in real Chromium.
// Run: node --test crates/trusty-browser/tests/js/form_field_names.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {plain} from "./fixture.mjs";

const source = await readFile(new URL("../../extension/pages_read.js", import.meta.url), "utf8");
const inner = new WeakMap(); // The real state of each node, as a browser keeps it: out of the page's reach.
const of = node => inner.get(node);
let built = 0; // The characters that innerText has built since the last read began.

class Node {
  constructor(state) { inner.set(this, {parent:null, kids:[], ...state}); }
  get nodeType() { return of(this).type; }
  get childNodes() { return of(this).kids; }
  get lastChild() { return of(this).kids.at(-1) ?? null; }
  get previousSibling() { const p = of(this).parent; return p ? of(p).kids[of(p).kids.indexOf(this) - 1] ?? null : null; }
  get parentElement() { const p = of(this).parent; return p && of(p).type === 1 ? p : null; }
  get ownerDocument() { return of(this).doc; }
  get isConnected() { return true; }
  get textContent() { return of(this).data ?? of(this).kids.map(k => k instanceof Text ? k.data : tc(k)).join(""); }
  get assignedSlot() {
    const p = of(this).parent, root = p && of(p).root;
    return root ? all(root).find(el => of(el).tag === "slot") ?? null : null;
  }
  getRootNode() { let n = this; while (of(n).parent) n = of(n).parent; return n; }
  get children() { return of(this).kids.filter(k => of(k).type === 1); }
  querySelectorAll(css) { return css === "*" ? all(this) : ["slot", "use"].includes(css) ? all(this).filter(el => of(el).tag === css) : []; }
  querySelector(css) { return css === "defs text,symbol text,clipPath text,mask text,pattern text,marker text" ?
    all(this).find(el => of(el).tag === "icon") ?? null : null; }
}
class Text extends Node { get data() { return of(this).data; } }
class Root extends Node {
  get host() { return of(this).host; }
  getElementById(id) { return all(this).find(el => of(el).attrs.id === id) ?? null; }
}
class Element extends Node {
  get localName() { return of(this).tag; }
  get shadowRoot() { return of(this).root ?? null; }
  get isContentEditable() { return false; }
  get innerText() { const text = shown(this) ? drawn(this) : ""; built += text.length; return text; }
  get contentDocument() { return of(this).frame ?? null; }
  get labels() { return []; }
  get href() { return {baseVal:of(this).attrs.href}; }
  getAttribute(name) { return of(this).attrs[name] ?? null; }
  hasAttribute(name) { return name in of(this).attrs; }
  matches() { return false; }
  closest() { return null; }
  contains(node) { return node === this || all(this).includes(node); }
  getClientRects() { return shown(this) ? [{}] : []; }
  checkVisibility(options) { return shown(this) && !(options?.contentVisibilityAuto && above(this).some(skipped)); }
}
const tc = node => Reflect.get(Node.prototype, "textContent", node);
const all = node => of(node).kids.filter(k => of(k).type === 1).flatMap(k => [k, ...all(k)]);
const css = node => ({display:"block", visibility:"visible", contentVisibility:"visible", cursor:"auto", whiteSpace:"normal", ...of(node).css});
// The flat-tree ancestors of `node`.
function above(node) {
  const {parent, host} = of(node), next = host ?? (parent && of(parent).root ? Reflect.get(Node.prototype, "assignedSlot", node) : parent);
  return next ? [next, ...above(next)] : [];
}
const shown = node => [node, ...above(node)].every(n => of(n).type !== 1 || css(n).display !== "none");
const skipped = node => css(node).contentVisibility === "auto";
const drawn = node => skipped(node) ? "" : of(node).kids.map(k => of(k).type === 3 ? of(k).data : shown(k) ? drawn(k) + "\n" : "").join("");

// Builds `[tag, {css, root, field, frame, host, ...attributes}, ...children]`; a string is a text node. `root` and `frame`
// are the children of its shadow root and of its document; its own document answers `host` with the one that has it.
function build(doc, spec) {
  if (typeof spec === "string") return new Text({type:3, data:spec, doc});
  const [tag, {css, root, field, frame, host, ...attrs} = {}, ...kids] = spec;
  const el = new Element({type:1, tag, attrs, css, doc});
  fill(doc, el, kids);
  if (root) of(el).root = fill(doc, new Root({type:11, host:el, doc}), root);
  if (frame) of(el).frame = open(["body", {}, ...frame], el);
  if (host) Object.defineProperty(doc, "host", {value:el});
  if (field) Object.defineProperty(el, field, {value:of(el).kids.find(k => of(k).attrs?.name === field)});
  return el;
}
function fill(doc, node, specs) {
  for (const spec of specs) { const kid = build(doc, spec); of(kid).parent = node; of(node).kids.push(kid); }
  return node;
}
function open(spec, frameElement = null) {
  const doc = new Root({type:9, doc:null}), view = {frameElement, getComputedStyle:css}, body = build(doc, spec);
  of(body).parent = doc; of(doc).kids.push(body);
  Object.assign(doc, {defaultView:view, title:"T", body, documentElement:body, createRange() {
    let node; return {selectNodeContents(n) { node = n; }, getClientRects:() => above(node).length && shown(node) ? [{}] : []};
  }});
  return doc;
}
const read = (...specs) => readBody(["body", {}, ...specs]);
function readBody(spec) {
  const doc = open(spec);
  built = 0;
  const ctx = vm.createContext({document:doc, location:{origin:"https://a.test", href:"https://a.test/"}, innerWidth:800,
    innerHeight:600, TextEncoder, WeakRef, crypto:globalThis.crypto});
  vm.runInContext(source, ctx);
  // The limit ends a climb that runs in a circle.
  return plain(vm.runInContext("TrustyPageRead.pageRead(512, {include_text:true})", ctx, {timeout:2000}));
}

const ICON = ["icon"], HIDDEN = {css:{display:"none"}};
const field = name => ["input", {name, ...HIDDEN}];
const form = (name, more = {}) => ["form", {field:name, ...more}, "FORM", ["p", {}, "KID"], ["p", HIDDEN, "LEAK"],
  ["p", {autocomplete:"one-time-code"}, "LEAK7"], ["div", {root:["NEST"]}], field(name)];
const NAMES = ["assignedSlot", "checkVisibility", "childNodes", "children", "closest", "getRootNode", "innerText", "lastChild",
  "nodeType", "parentElement", "previousSibling", "querySelector", "querySelectorAll", "shadowRoot"];

for (const name of NAMES) {
  test(`a form with a field named ${name} gives the text of its page and its own`, () => {
    const page = field => [["p", {}, "TOP"], ICON, form(field), ["div", {root:[form(field)]}],
      ["div", {root:[["slot", {css:{display:"contents"}}]]}, ICON, form(field, {css:{display:"contents"}})]];
    const result = read(...page(name)), count = word => result.text.split(word).length - 1;
    assert.deepEqual([count("TOP"), count("FORM"), count("KID"), count("NEST"), count("LEAK")], [1, 3, 3, 3, 0], result.text);
    assert.deepEqual(result, read(...page("plain")));
  });

  test(`a form with a field named ${name} that holds undrawn SVG text gives its text`, () => {
    const result = read(["p", {}, "TOP"], ["form", {field:name}, field(name), "FORM", ICON, ["p", {}, "KID"]]);
    assert.deepEqual(result.text.split(/\s+/).filter(Boolean), ["TOP", "FORM", "KID"]);
  });

  test(`a form with a field named ${name} in an SVG definition gives what a <use> draws of it`, () => {
    for (const [drawn, attrs, part] of [["the form", {id:"d"}, "WORD"], ["a part of it", {}, ["p", {id:"d"}, "WORD"]]]) {
      const result = read(["p", {}, "TOP"], ICON, ["defs", {}, ["form", {field:name, ...attrs}, field(name), part]], ["use", {href:"#d"}]);
      assert.deepEqual(result.text.split(/\s+/).filter(Boolean), ["TOP", "WORD"], drawn);
    }
  });

  test(`a form with a field named ${name} is counted when it is skipped off-screen`, () => {
    const result = read(["p", {}, "TOP"], ["form", {field:name, css:{contentVisibility:"auto"}}, "OWN", field(name)]);
    assert.equal(result.text.trim(), "TOP");
    assert.deepEqual(result.text_omitted, [{kind:"offscreen_text", count:1}]);
  });

  test(`a form with a field named ${name} in a secret field keeps the secret whole`, () => {
    const result = read(["div", {autocomplete:"one-time-code", ...HIDDEN}, "8841", ["form", {field:name}, field(name), ["b", {}, "2210"]]],
      ["p", {}, "TOP 8841 2210"]);
    assert.equal(result.text.trim(), "TOP");
  });
}

const CONTENTS = {css:{display:"contents"}};
for (const [what, spec, text] of [
  ["skipped text off-screen", ["body", {}, ["p", {host:true}, "TOP"], ["div", {css:{contentVisibility:"auto"}}, "OWN"]], "TOP"],
  ["a body without a box", ["body", CONTENTS, ["div", {host:true, ...CONTENTS}, "TOP"]], "TOP"],
  ["a frame", ["body", {}, ["p", {}, "TOP"], ["iframe", {frame:[["p", {host:true}, "KID"]]}]], "TOP\n\n[within iframe #1]\nKID"],
]) {
  test(`a document that answers an element for host is no shadow root: ${what}`, () => {
    assert.equal(readBody(spec).text.trim(), text);
  });
}

test("innerText is not asked of each shown element with text of its own", () => {
  let nested = ["div", {}, "0123456789"];
  for (let i = 0; i < 100; i++) nested = ["div", {}, "0123456789", nested];
  const {text} = read(nested);
  assert.ok(text.length > 1000);
  assert.ok(built < 3 * text.length, `${built} characters built for a text of ${text.length}`);
});
