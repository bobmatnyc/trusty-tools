// #14814: which frames a read calls unreadable. The shipped pageFrames and pageDom run in a model of a tab's windows,
// with Chrome's rule for what one document may ask another: a window of another origin gives its parent, its top, its
// frames and nothing else. Whether Chromium itself injects into each kind is for tests/extension/test_page_dom.mjs.
// Run: node --test crates/trusty-browser/tests/js/frame_kinds.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {codeFixture, plain, seedRow} from "./fixture.mjs";

const A = "https://a.test", B = "https://b.test", URL_A = A + "/list";
const PANEL = "jabfhcolknbbdajilgpficniedhcfahc", SIDE = {id:PANEL, url:"chrome-extension://" + PANEL + "/architect_panel.html"};
class Element { hasAttribute(name) { return name in this.attrs; } }

// A frame: `origin` is what the document's own origin says, `key` who may ask it (the origin, unless it is opaque or
// has a document.domain), `href` its address. Its text is zz-<name>-zz. `attrs` are more attributes of its element, such
// as a `src` that led elsewhere; `closed` and `open` put it in a shadow root.
const frame = (name, origin, href, kids = [], more = {}) => ({name, origin, key:origin, href, kids, ...more});
const srcdoc = (name, origin = A, kids = []) => frame(name, origin, "about:srcdoc", kids);
const opaque = (name, href, kids = []) => frame(name, "null", href, kids, {key:Symbol(name)});

function tab(kids) {
  const top = frame("top", A, URL_A, kids), all = [], views = new Map();
  let caller = null;
  const may = (from, to) => from.key === to.key;
  // The window of `to` as the script of `from` has it; the same object each time.
  function view(from, to) {
    const key = from.id + ">" + to.id;
    if (views.has(key)) return views.get(key);
    const seen = new Proxy({}, {get(_, name) {
      if (name === "parent") return view(from, to.up ?? to);
      if (name === "top") return view(from, top);
      if (name === "length") return to.kids.filter(k => !k.closed && !k.open).length;
      if (/^[0-9]+$/.test(String(name))) { const kid = to.kids.filter(k => !k.closed && !k.open)[name]; return kid && view(from, kid); }
      if (!may(from, to)) throw new Error("SecurityError");
      if (name === "location") return to.location;
      if (name === "origin") return to.origin;
      if (name === "document") return to.document;
      if (name === "frameElement") return to.up && may(from, to.up) ? to.owner : null;
      if (name === "getComputedStyle") return () => ({visibility:"visible"});
      return undefined;
    }});
    views.set(key, seen);
    return seen;
  }
  const chain = nodes => nodes.map((n, i) => Object.assign(n, {nextSibling:nodes[i + 1] ?? null}));
  const el = (doc, localName, attrs, nodes) => Object.assign(new Element(), {nodeType:1, localName, prefix:null, nodes, attrs,
    namespaceURI:"http://www.w3.org/1999/xhtml", firstChild:chain(nodes)[0] ?? null, ownerDocument:doc, root:null,
    attributes:Object.entries(attrs).map(([name, value]) => ({name, value})), getAttribute:name => attrs[name] ?? null,
    getClientRects:() => [1], checkVisibility:() => true});
  const under = nodes => nodes.flatMap(n => n.nodeType === 1 ? [n, ...under(n.nodes)] : []);
  (function build(f, up) {
    Object.assign(f, {up, id:all.push(f) - 1, location:{href:f.href, origin:new URL(f.href).origin}});
    const doc = f.document = {nodeType:9, readyState:"complete", baseURI:f.href, nextSibling:null,
      get defaultView() { return view(caller, f); }};
    const nodes = f.kids.map(kid => {
      build(kid, f);
      kid.owner = el(doc, "iframe", {...(kid.href.startsWith("http") ? {src:kid.href} : {}), ...kid.attrs}, []);
      Object.defineProperties(kid.owner, {contentWindow:{get:() => view(caller, kid)},
        contentDocument:{get:() => may(caller, kid) ? kid.document : null}});
      if (!kid.closed && !kid.open) return kid.owner;
      const host = el(doc, "div", {}, []), shadow = {mode:kid.open ? "open" : "closed", firstChild:kid.owner,
        querySelectorAll:() => [kid.owner]};
      if (kid.open) host.shadowRoot = shadow;
      host.root = shadow;
      kid.owner.nextSibling = null;
      return host;
    });
    nodes.push({nodeType:3, data:"zz-" + f.name + "-zz"});
    const html = el(doc, "html", {}, nodes);
    Object.assign(doc, {documentElement:html, firstChild:chain([html])[0], querySelectorAll:() => under([html])});
  })(top, null);
  // Runs an injected function in `f` from its source alone, as Chrome does.
  const run = (f, func, args = []) => {
    caller = f;
    const window = view(f, f);
    const ctx = vm.createContext({window, self:window, location:f.location, origin:f.origin, document:f.document, Element, URL,
      performance:{now:() => 0}, chrome:{dom:{openOrClosedShadowRoot:e => e.root}}, args});
    return plain(vm.runInContext("(" + func.toString() + ")(...args)", ctx));
  };
  return {all, run};
}

// The shipped worker on that tab. `may` are the origins it may not read.
async function browser(kids, shut = []) {
  const f = await codeFixture({tabs:{7:{origin:A, title:"T", active:true}}}), model = tab(kids), inspected = [];
  let frames = null;
  f.perms.held = true;
  f.perms.closed = shut;
  f.tabs.get(7).url = URL_A;
  const idOf = d => d.id ? "d" + d.id : "doc-7", inject = f.chrome.scripting.executeScript;
  const unread = d => model.run(d, frames).frames.filter(e => e.unread).length;
  // Chrome runs nothing in a document of a site without permission.
  const open = model.all.filter(d => !shut.includes(d.origin));
  f.chrome.scripting.executeScript = async call => {
    const {target, func, args} = call;
    if (!["pageFrames", "pageDom", "pageInspect"].includes(func?.name)) return inject(call);
    const docs = open.filter(d => target.allFrames || target.documentIds?.includes(idOf(d)) || target.frameIds?.includes(d.id));
    if (func.name === "pageFrames") frames = func;
    return docs.map(d => {
      if (func.name !== "pageInspect") return {frameId:d.id, documentId:idOf(d), result:model.run(d, func, args)};
      inspected.push(d.name);
      return {frameId:d.id, documentId:idOf(d), result:{origin:d.location.origin, url:d.href, title:"T",
        ...(args[0] === "find" ? {matches:[]} : {text:args[2].include_text ? d.name : "", elements:[]}), truncated:false,
        // The in-page count, which takes every frame that the document may not enter as unread.
        ...(args[2].include_text && unread(d) ? {text_omitted:[{kind:"unreadable_frame", count:unread(d)}]} : {})}};
    });
  };
  const grant = seedRow(f, "g-1"), pin = {document:"doc-7", url:URL_A};
  const go = async (op, fields) => {
    const got = await f.command(op, {grant, tab:7, document:"doc-7", ...fields});
    assert.equal(got.ok, true, JSON.stringify(got));
    return got.result;
  };
  return {f, model, inspected, idOf, dom:() => go("page_dom", {pin, cursor:null, max_chars:250000}),
    read:(include_text = true) => go("page_read", {scope_ref:null, max_chars:50000, viewport_only:false, include_text}),
    find:() => go("page_find", {role:null, name:"none", text:null, within_ref:null, limit:10}),
    send:denied => new Promise(done => f.chrome.runtime.onMessage.fire({type:"panel_send", thread:"pn-T01", text:"look", window:1,
      page:{tab:7, document:"doc-7", url:URL_A, origin:A, title:"T"}, ...(denied ? {denied} : {})}, SIDE, done)).then(plain),
    card:() => new Promise(done => f.chrome.runtime.onMessage.fire({type:"panel_page", window:1},
      SIDE, done)).then(got => plain(got).card)};
}

const B_IN = () => frame("b", B, B + "/x");
// Each: the frames, the sites without permission, the documents page_dom must send, `missing` frames, denied reasons.
const KINDS = {
  "an address of the same site":[() => [frame("x", A, A + "/x")], [], ["x"], 0, []],
  "srcdoc":[() => [srcdoc("x")], [], ["x"], 0, []],
  "about:blank":[() => [frame("x", A, "about:blank")], [], ["x"], 0, []],
  "blob: of the page":[() => [frame("x", A, "blob:" + A + "/1")], [], ["x"], 0, []],
  "srcdoc inside a srcdoc":[() => [srcdoc("x", A, [srcdoc("y")])], [], ["x", "y"], 0, []],
  "srcdoc in a closed shadow root":[() => [{...srcdoc("x"), closed:true}], [], ["x"], 0, []],
  "a sandbox with allow-same-origin":[() => [srcdoc("x"), frame("y", A, A + "/y")], [], ["x", "y"], 0, []],
  "the same document.domain":[() => [frame("x", "https://sub.a.test", "https://sub.a.test/", [], {key:A})], [], ["x"], 0, []],
  "a sandboxed srcdoc":[() => [opaque("x", "about:srcdoc")], [], [], 1, ["opaque"]],
  "a sandboxed address of the same site":[() => [opaque("x", A + "/x")], [], ["x"], 0, []], // Permission goes by address.
  "data:":[() => [opaque("x", "data:text/html,x")], [], [], 1, ["opaque"]],
  "a sandbox in a sandbox":[() => [opaque("x", "about:srcdoc", [opaque("y", "about:srcdoc")])], [], [], 1, ["opaque"]],
  "a sandbox inside a srcdoc":[() => [srcdoc("x", A, [opaque("y", "about:srcdoc")])], [], ["x"], 1, ["opaque"]],
  "another site":[() => [B_IN()], [], ["b"], 0, []],
  "another site without permission":[() => [B_IN()], [B], [], 1, ["no_permission"]],
  "another site inside a srcdoc":[() => [srcdoc("x", A, [B_IN()])], [], ["x", "b"], 0, []],
  "another site without permission inside a srcdoc":[() => [srcdoc("x", A, [B_IN()])], [B], ["x"], 1, ["no_permission"]],
  "srcdoc of another site":[() => [frame("b", B, B + "/", [srcdoc("x", B)])], [], ["b", "x"], 0, []],
  "the page's own site inside another site":[() => [frame("b", B, B + "/", [frame("x", A, A + "/x", [srcdoc("y")])])], [],
    ["b", "x", "y"], 0, []],
};

// The documents page_read asks by themselves; the walk of the one above covers the rest.
const OWN = {"another site":["b"], "another site inside a srcdoc":["b"], "srcdoc of another site":["b"],
  "the page's own site inside another site":["b", "x"], "a sandboxed address of the same site":["x"]};

for (const [kind, [kids, shut, sent, missing, denied]] of Object.entries(KINDS)) {
  test(`page_dom sends a frame once or names it, never both: ${kind}`, async () => {
    const {model, dom} = await browser(kids(), shut), got = await dom();
    for (const {name} of model.all) {
      const times = got.html.split("zz-" + name + "-zz").length - 1;
      assert.equal(times, name === "top" || sent.includes(name) ? 1 : 0, name);
    }
    // The broker sets `complete` when the read has ended and both lists are empty (src/pages_dom.rs `shaped`).
    assert.deepEqual([got.denied_frames.map(d => d.reason), got.missing, got.next_cursor],
      [denied, missing ? [{kind:"frame", count:missing}] : [], null]);
  });
  test(`the panel counts only a frame that page_dom does not send: ${kind}`, async () => {
    const card = await (await browser(kids(), shut)).card();
    // No word about a sandboxed or data: frame: its source is an attribute of the page, which goes along.
    assert.deepEqual([card.page.tab, card.denied], [7, denied.filter(reason => reason !== "opaque").length || undefined]);
  });
  test(`page_read reads a frame once: ${kind}`, async () => {
    const {inspected, read} = await browser(kids(), shut), got = await read();
    assert.deepEqual([inspected, got.denied_frames?.map(d => d.reason) ?? [], got.text_omitted], [["top", ...(OWN[kind] ?? [])], denied, undefined]);
  });
}

// The limit denies a site by frame, the panel speaks of a site: one that is partly sent is not one it cannot read.
test("the panel does not call a site unreadable when some of its frames are sent", async () => {
  const many = () => [...Array.from({length:9}, (_, i) => frame("b" + i, B, B + "/" + i)), opaque("x", "about:srcdoc")];
  const got = await (await browser(many())).dom();
  assert.ok(got.html.includes("zz-b7-zz") && !got.html.includes("zz-b8-zz"));
  assert.deepEqual([got.denied_frames, got.missing],
    [[{origin:B, reason:"frame_limit"}, {origin:"null", reason:"opaque"}], [{kind:"frame", count:2}]]);
  assert.equal((await (await browser(many())).card()).denied, undefined);
});

// Where a frame's `src` and the document in it differ. Permission is missing for C, D and http.
const C = "https://c.test", D = "https://d.test", E = "https://e.test", HTTP = "http://b.test", SHUT = [C, D, HTTP];
const led = (name, src, origin, kids = [], more = {}) => frame(name, origin, origin + "/" + name, kids, {attrs:{src:src + "/go"}, ...more});
const stays = (name, origin = C, more = {}) => frame(name, origin, origin + "/" + name, [], more);
const sites = Array.from({length:25}, (_, i) => `https://s${i}.test`);
const no = (origin, reason = "no_permission") => ({origin, reason});
const SECRET = '<input type="password" value="zz-source-zz">';
// Each: the frames, those page_dom sends, those it does not, denied_frames, the panel's number.
const LED = {
  "led to a site with permission":[() => [led("x", C, B)], ["x"], 0, [], 0],
  "led from http to https":[() => [led("x", HTTP, B)], ["x"], 0, [], 0],
  "led to a site without permission":[() => [led("x", B, C)], [], 1, [no(B, "navigated")], 0],
  "led from one site without permission to another":[() => [led("x", C, D)], [], 1, [no(C)], 1],
  "led to a document without an origin":[() => [opaque("x", "about:blank", []), led("y", C, B)].map((f, i) => i ? f : {...f, attrs:{src:C + "/go"}}),
    ["y"], 1, [no("null", "opaque")], 0],
  "two of one src, one led away":[() => [led("x", C, B), stays("y")], ["x"], 1, [no(C)], 1],
  "two of one src, the other led away":[() => [stays("y"), led("x", C, B)], ["x"], 1, [no(C)], 1],
  "two of one site with permission, one led out":[() => [stays("x", B), led("y", B, C)], ["x"], 1, [no(B, "navigated")], 0],
  "the src of one is the landing of the other":[() => [led("x", C, B), led("y", B, C)], ["x"], 1, [no(B, "navigated")], 0],
  "the landing of one is the src of the other, which stays":[() => [led("x", B, C), stays("y")], [], 2, [no(C), no(B, "navigated")], 1],
  "led away inside a frame of another site":[() => [frame("b", B, B + "/", [led("x", C, E)])], ["b", "x"], 0, [], 0],
  "led to the page's own site inside another site":[() => [frame("b", B, B + "/", [led("x", C, A)])], ["b", "x"], 0, [], 0],
  "one that stays inside a frame of another site":[() => [frame("b", B, B + "/", [stays("x")]), led("y", C, B)], ["b", "y"], 1, [no(C)], 1],
  "led away inside a srcdoc":[() => [srcdoc("x", A, [led("y", C, B)])], ["x", "y"], 0, [], 0],
  "nine led to one site":[() => Array.from({length:9}, (_, i) => led("x" + i, C, B)), ["x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7"], 1,
    [no(B, "frame_limit")], 0],
  "a ninth frame of a site of its own":[() => [...Array.from({length:8}, (_, i) => led("x" + i, C, B)), stays("y", E)],
    ["x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7"], 1, [no(E, "frame_limit")], 1],
  "25 sites and one led away":[() => [led("x", C, B), ...sites.map((origin, i) => stays("s" + i, origin))], ["x"], 25,
    sites.slice(0, 20).map(origin => no(origin)), 20],
  "20 sites after two without an origin":[() => [opaque("o", "about:srcdoc"), ...sites.slice(0, 20).map((origin, i) => stays("s" + i, origin))], [], 21,
    [no("null", "opaque"), ...sites.slice(0, 19).map(origin => no(origin))], 20],
  // In open shadow roots all frames share one place.
  "led away in a shadow root":[() => [led("x", C, B, [], {open:true})], ["x"], 0, [], 0],
  "stays in a shadow root":[() => [stays("x", C, {open:true})], [], 1, [no(C)], 1],
  "two in shadow roots, one led away":[() => [led("x", C, B, [], {open:true}), stays("y", C, {open:true})], ["x"], 1, [no(C)], 0],
  "two with permission in shadow roots, one led out":[() => [stays("x", B, {open:true}), led("y", B, C, [], {open:true})], ["x"], 1,
    [no(B, "navigated")], 0],
  // Which document the inner frame is in cannot be known: the count of page_dom says so too.
  "led away below a shadow root":[() => [frame("b", B, B + "/", [led("x", C, E)], {open:true})], ["b", "x"], 1, [no(C)], 0],
  "stays below a shadow root":[() => [frame("b", B, B + "/", [stays("x")], {open:true})], ["b"], 1, [no(C)], 1],
  // The source of these is in an attribute of the page; the document made from it is not read.
  "the source of a sandboxed srcdoc":[() => [{...opaque("x", "about:srcdoc"), attrs:{sandbox:"", srcdoc:SECRET}}], ["source"], 1, [no("null", "opaque")], 0],
  "the source of a data: address":[() => [{...opaque("x", "data:text/html,x"), attrs:{src:"data:text/html," + SECRET}}], ["source"], 1,
    [no("null", "opaque")], 0],
  "a sandboxed srcdoc beside a site that stays":[() => [{...opaque("x", "about:srcdoc"), attrs:{sandbox:"", srcdoc:SECRET}}, stays("y")], ["source"], 2,
    [no("null", "opaque"), no(C)], 1],
};
const shutOf = [...SHUT, ...sites];
// Frames a permission lets in, in the order they are read; the walk of the document above covers the others.
const roots = model => model.all.filter(d => d.up && d.key !== d.up.key && typeof d.key === "string" && !shutOf.includes(d.origin));

for (const [kind, [kids, sent, missing, denied, count]] of Object.entries(LED)) {
  test(`page_dom names exactly what it does not send: ${kind}`, async () => {
    const {model, dom} = await browser(kids(), shutOf), got = await dom();
    for (const name of [...model.all.map(d => d.name), "source"]) {
      assert.equal(got.html.split("zz-" + name + "-zz").length - 1, name === "top" || sent.includes(name) ? 1 : 0, name);
    }
    assert.deepEqual([got.denied_frames, got.missing, got.next_cursor], [denied, missing ? [{kind:"frame", count:missing}] : [], null]);
  });
  test(`the panel counts a site only when one of its frames surely stays unread: ${kind}`, async () => {
    assert.equal((await (await browser(kids(), shutOf)).card()).denied, count || undefined);
  });
  test(`page_read and page_find name the same sites and read each frame once: ${kind}`, async () => {
    const {model, inspected, read, find, idOf} = await browser(kids(), shutOf), expected = ["top", ...roots(model).slice(0, 8).map(d => d.name)];
    const got = await read();
    assert.deepEqual(inspected.splice(0), expected);
    // With text, `unreadable_frame` stands for a frame of a site with permission that gave no answer.
    assert.deepEqual(got.denied_frames ?? [], denied.filter(d => d.reason !== "navigated"));
    if (denied.some(d => d.reason === "navigated")) assert.ok(got.text_omitted.find(e => e.kind === "unreadable_frame").count > 0);
    for (const {id, document} of got.frames?.slice(1) ?? []) {
      const own = model.all.find(d => d.id === id);
      assert.equal(idOf(own), document);
      // A frame that shares its place in the shadow roots can be withheld, never given as another's.
      const part = got.text.split(got.text_marker + " [frame " + id + "]\n")[1]?.split("\n")[0];
      assert.ok(part === own.name || (part === undefined && got.text_omitted.some(e => e.kind === "unplaced_frame")), own.name);
    }
    for (const plainly of [() => read(false), find]) {
      assert.deepEqual((await plainly()).denied_frames ?? [], denied);
      assert.deepEqual(inspected.splice(0), expected);
    }
  });
}

test("a frame that gives no answer yet takes no site into the panel, and the reply names it", async () => {
  const b = await browser([led("x", C, B)], shutOf), inject = b.f.chrome.scripting.executeScript;
  b.f.chrome.scripting.executeScript = async call => (await inject(call)).map(hit => hit.frameId && call.target.allFrames ? {...hit, result:null} : hit);
  assert.equal((await b.card()).denied, undefined);
  const got = await b.dom();
  assert.deepEqual([got.denied_frames, got.missing], [[no(C)], [{kind:"frame", count:1}]]);
});

test("frames that moved up while they were asked take no site into the panel", async () => {
  const b = await browser([stays("gone", B), led("x", C, B)], shutOf), inject = b.f.chrome.scripting.executeScript;
  // The first frame was taken out after the page had listed both.
  b.f.chrome.scripting.executeScript = async call => {
    const hits = await inject(call);
    return call.func?.name === "pageFrames" ? hits.filter(h => h.frameId !== 1).map(h => h.frameId === 2 ? {...h, result:{...h.result, place:"7"}} : h) : hits;
  };
  assert.equal((await b.card()).denied, undefined);
});

test("a frame that goes elsewhere between the plan and the read is named, and is no site in the panel", async () => {
  const b = await browser([led("x", C, B)], shutOf), inject = b.f.chrome.scripting.executeScript;
  b.f.chrome.scripting.executeScript = async call => {
    if (call.target.documentIds?.includes("d1")) throw new Error("No document with id");
    return inject(call);
  };
  assert.equal((await b.card()).denied, undefined);
  const got = await b.dom();
  assert.deepEqual([got.denied_frames, got.missing], [[no(B, "navigated")], [{kind:"frame", count:1}]]);
});

test("a send whose frame was led to a site with permission meanwhile is held until the panel shows it", async () => {
  const before = await browser([stays("x")], shutOf), after = await browser([led("x", C, B)], shutOf);
  assert.equal((await before.card()).denied, 1);
  const held = await after.send(1);
  assert.deepEqual([held.error, held.card.page.tab, held.card.denied], ["PageChanged", 7, undefined]);
  const other = await before.send(0);
  assert.deepEqual([other.error, other.card.denied], ["PageChanged", 1]);
});
