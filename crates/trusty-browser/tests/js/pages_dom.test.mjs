// #14814: the full DOM of an attached page (extension/pages_dom.js). The markup is written from a stand-in DOM whose
// properties sit on prototypes, as Chrome's do; the paging runs on the shipped worker over the fake Chrome. Real pages
// are in tests/extension/test_page_dom.mjs. Invented values only.
// Run: node --test crates/trusty-browser/tests/js/pages_dom.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {codeFixture, plain, seedRow, settle} from "./fixture.mjs";

const source = await readFile(new URL("../../extension/pages_dom.js", import.meta.url), "utf8");
const tool = vm.createContext({});
vm.runInContext(source, tool);
const {pageDom, pageEnd, unread} = tool.TrustyPageDom;
const URL_A = "https://a.test/list#/one", MARK = "0123456789";

// Node and Element with every property on the prototype. `own` are a page's own properties on one node.
class Node {
  #d;
  constructor(d) { this.#d = {kids:[], ...d}; for (const k of this.#d.kids) k.up = this; }
  at(name) { return this.#d[name]; }
  get nodeType() { return this.#d.type; }
  get firstChild() { return this.#d.kids[0] ?? null; }
  get nextSibling() { const all = this.up?.at("kids") ?? []; return all[all.indexOf(this) + 1] ?? null; }
  get data() { return this.#d.data; }
  get name() { return this.#d.name; }
  get publicId() { return ""; }
  get systemId() { return ""; }
  get readyState() { return this.#d.ready ?? "complete"; }
  get defaultView() { return this.#d.view ?? null; }
  get mode() { return this.#d.mode; }
  append(node) { node.up = this; this.#d.kids.push(node); }
}
class Element extends Node {
  get namespaceURI() { return this.at("ns") ?? "http://www.w3.org/1999/xhtml"; }
  get localName() { return this.at("tag"); }
  get prefix() { return null; }
  get attributes() { return Object.entries(this.at("attrs")).map(([name, value]) => ({name, value})); }
  get shadowRoot() { const root = this.at("root"); return root?.mode === "open" ? root : null; }
  get content() { return this.at("content"); }
  hasAttribute(name) { return name in this.at("attrs"); }
}
const text = data => new Node({type:3, data});
const node = k => typeof k === "string" ? text(k) : k;
const h = (tag, attrs = {}, kids = [], more = {}, own = {}) =>
  Object.assign(new Element({type:1, tag, attrs, kids:kids.map(node), ...more}), own);
const shadow = (mode, ...kids) => new Node({type:11, mode, kids:kids.map(node)});
const page = (...kids) => new Node({type:9, kids:kids.map(node)});

// Runs the function as Chrome does: from its source alone, in a world that has only the page's globals.
function read(document, {room = 4e6, ms = 1e9, href = URL_A, chromeDom = true, overlay, clock = () => 0, frames = []} = {}) {
  const window = {length:frames.length, ...frames};
  Object.assign(window, {top:window, parent:window});
  const ctx = vm.createContext({window, document, Element, location:{href, origin:"https://a.test"}, performance:{now:clock},
    ...(overlay ? {trustyOverlay:{host:overlay}} : {}),
    chrome:chromeDom ? {dom:{openOrClosedShadowRoot:el => el.at("root") ?? null}} : {}});
  ctx.args = [URL_A, MARK, room, ms];
  return plain(vm.runInContext("(" + pageDom.toString() + ")(...args)", ctx));
}

test("the markup has attributes, late nodes, both kinds of shadow root and same-origin frames", () => {
  const inner = page(h("p", {}, ["in frame"]));
  const body = h("body", {class:"a & \"b\"", "data-x":"<1>"}, [
    new Node({type:8, data:" note "}), "1 < 2 & 3\u00a0",
    h("div", {}, [], {root:shadow("open", h("i", {}, ["open text"]))}),
    h("div", {}, ["slotted"], {root:shadow("closed", h("b", {}, [], {root:shadow("closed", "deep")}))}),
    h("iframe", {src:"/x"}, [], {}, {contentDocument:inner, contentWindow:{}}),
    h("script", {}, ["if (a < b) go();"]), h("br"), h("template", {}, [], {content:shadow("t", h("u", {}, ["in template"]))})]);
  const doc = page(new Node({type:10, name:"html"}), h("html", {}, [body]));
  body.append(h("em", {hidden:""}, ["late"]));
  const got = read(doc);
  const m = what => `<!--${MARK} ${what}-->`;
  assert.equal(got.html, '<!DOCTYPE html><html><body class="a &amp; &quot;b&quot;" data-x="&lt;1&gt;"><!-- note -->1 &lt; 2 &amp; 3&nbsp;'
    + `<div>${m("shadow open")}<i>open text</i>${m("end")}</div>`
    + `<div>${m("shadow closed")}<b>${m("shadow closed")}deep${m("end")}</b>${m("end")}slotted</div>`
    + `<iframe src="/x">${m("frame")}<p>in frame</p>${m("end")}</iframe>`
    + "<script>if (a < b) go();</script><br><template><u>in template</u></template><em hidden=\"\">late</em></body></html>");
  assert.deepEqual(got.frames, []);
  assert.ok(Object.values(got.seen).every(n => n === 0), JSON.stringify(got.seen));
});

test("nothing is masked: secret fields give their value, and live state that differs from the markup is added", () => {
  const field = (attrs, own) => h("input", attrs, [], {}, {type:"text", defaultValue:attrs.value ?? "", ...own});
  const got = read(page(
    field({type:"password", autocomplete:"current-password"}, {type:"password", value:"zz-pass\"1"}),
    field({name:"same", value:"v"}, {value:"v"}),
    field({type:"checkbox"}, {type:"checkbox", value:"on", checked:true}),
    field({type:"file"}, {type:"file", value:"C:\\fakepath\\a", files:[{name:"a.txt"}]}),
    h("textarea", {}, ["old"], {}, {value:"zz-new", defaultValue:"old"}), h("option", {}, ["o"], {}, {selected:true})));
  assert.equal(got.html, `<input type="password" autocomplete="current-password" ${MARK}-value="zz-pass&quot;1">`
    + `<input name="same" value="v"><input type="checkbox" ${MARK}-checked="true">`
    + `<input type="file" ${MARK}-files="[&quot;a.txt&quot;]"><textarea ${MARK}-value="zz-new">old</textarea>`
    + `<option ${MARK}-selected="true">o</option>`);
});

test("a form cannot hide its content behind fields that carry the names of its properties", () => {
  const own = Object.fromEntries(["firstChild","nextSibling","attributes","localName","nodeType","shadowRoot"].map(k => [k, {}]));
  const form = h("form", {action:"/go"}, [h("p", {}, ["inside"])]);
  for (const [key, value] of Object.entries(own)) Object.defineProperty(form, key, {value});
  assert.equal(read(page(form, "after")).html, '<form action="/go"><p>inside</p></form>after');
});

test("what is not in the markup is counted, and the page cannot write a marker", () => {
  const blocked = h("iframe", {}, [], {}, {contentWindow:{}});
  Object.defineProperty(blocked, "contentDocument", {get() { throw new Error("no"); }});
  const at = {id:1};
  const listed = h("iframe", {}, [], {}, {contentWindow:at, contentDocument:null});
  const loading = new Node({type:9, ready:"loading", kids:[text("half")]});
  const got = read(page(blocked, listed, h("embed", {src:"/x.pdf"}), "a\ud800b\ud83d\ude00",
    h("iframe", {}, [], {}, {contentWindow:{}, contentDocument:loading})), {frames:[at]});
  assert.deepEqual(got.frames, ["?", "0"]);
  assert.deepEqual(got.seen, {embed:1, closed_shadow:0, still_loading:1, size_limit:0, time_limit:0, replaced_characters:1});
  assert.ok(got.html.includes("a\ufffdb\ud83d\ude00") && got.html.includes(`<!--${MARK} other frame at 0-->`));
  assert.equal(read(page(h("x-a"), h("svg", {}, [], {ns:"http://www.w3.org/2000/svg"})), {chromeDom:false}).seen.closed_shadow, 1);
});

test("a read that meets its size or its time says so and ends with the cut marker", () => {
  const long = read(page(h("p", {}, ["x".repeat(500)])), {room:100});
  assert.deepEqual([long.seen.size_limit, long.html], [1, "<p>" + "x".repeat(97) + `<!--${MARK} cut-->`]);
  let now = 0;
  const slow = read(page(...Array.from({length:2000}, () => h("p"))), {ms:10, clock:() => now += 6});
  assert.equal(slow.seen.time_limit, 1);
  assert.ok(slow.html.endsWith(`<!--${MARK} cut-->`));
});

test("another address gives no markup, and the extension's own banner is left out", () => {
  assert.deepEqual(read(page("zz"), {href:"https://a.test/other"}), {error:"DocumentChanged"});
  const banner = h("div", {id:"ours"});
  assert.equal(read(page(banner, h("p")), {overlay:banner}).html, "<p></p>");
});

test("a frame is never taken for read when another one in its place may be", () => {
  const cases = [[["0", "1"], ["0"], 1], [["?", "?"], ["?"], 1], [["?/0"], ["?/0"], 1], [["0/?"], ["0/?"], 0], [["0"], [], 1],
    [[], ["3"], 0]];
  for (const [places, got, want] of cases) assert.equal(unread(places, got), want, JSON.stringify([places, got]));
});

test("the pages join to the whole markup and each fits its size", () => {
  const html = "<p>a\"\\\n</p>\u00e9\ud83d\ude00\u0001\u007f".repeat(400), parts = [];
  for (let at = 0; at < html.length;) {
    const to = pageEnd(html, at, 1000), part = html.slice(at, to);
    assert.ok(to > at && part.isWellFormed());
    assert.ok(JSON.stringify(part).replace(/[^\x20-\x7e]/g, "\\u0000").length <= 1002);
    parts.push(part);
    at = to;
  }
  assert.equal(parts.join(""), html);
  // Chrome may write `<` as six bytes: a page of them still fits the 1 MiB frame.
  assert.equal(pageEnd("<".repeat(250000), 0, 250000), 150000);
});

const PIN = {document:"doc-7", url:URL_A};
const ok = (html, more = {}) => ({origin:"https://a.test", place:"", html, seen:{}, frames:[], ...more});
async function worker(options = {}) {
  const f = await codeFixture({held:true, ...options}), grant = seedRow(f, "g-1"), t = f.tabs.get(7);
  f.perms.held = true;
  t.url = URL_A;
  t.html = "<p>zz-one</p>".repeat(300);
  t.byFunc = {pageDom:() => ok(t.html)};
  const ask = (fields = {}) => f.command("page_dom", {grant, tab:7, document:"doc-7", pin:PIN, cursor:null, max_chars:1000, ...fields});
  return {f, t, ask, grant};
}
const refusal = ({ok, error}) => ({ok, error});
const ENDED = {ok:false, error:"DomReadEnded"};

test("a change under the same address is in no later page", async () => {
  const {f, t, ask} = await worker(), whole = t.html;
  let got = (await ask()).result, joined = got.html;
  assert.deepEqual([got.offset, got.total, got.document, got.missing, got.denied_frames], [0, whole.length, "doc-7", [], []]);
  assert.match(got.marker, /^[0-9a-f]{10}$/);
  t.html = "<p>zz-two</p>";
  while (got.next_cursor) {
    const reply = await ask({cursor:got.next_cursor});
    assert.equal(reply.ok, true, JSON.stringify(reply));
    assert.equal(reply.result.offset, joined.length);
    got = reply.result;
    joined += got.html;
  }
  assert.equal(joined, whole);
  assert.equal(f.ran.filter(r => r.func === "pageDom").length, 1);
  assert.equal((await ask()).result.html, "<p>zz-two</p>");
});

test("a page that changed between two pages ends the read, also when it comes back", async () => {
  for (const change of [{url:"https://a.test/list#/two"}, {doc:"doc-7-1"}]) {
    const {t, ask} = await worker(), before = {url:t.url, doc:t.doc};
    const cursor = (await ask()).result.next_cursor;
    Object.assign(t, change);
    const got = await ask({cursor});
    assert.deepEqual(refusal(got), {ok:false, error:"DocumentChanged"});
    assert.equal(JSON.stringify(got).includes("zz-"), false);
    Object.assign(t, before);
    assert.deepEqual(refusal(await ask({cursor})), ENDED);
  }
});

test("a cursor of another read, grant or page is refused", async () => {
  for (const wrong of [([, at]) => ({cursor:"0".repeat(32) + "." + at}), ([id, at]) => ({cursor:id + "." + (Number(at) + 1)}),
    ([id, at]) => ({cursor:id + "." + at, grant:"g-2"})]) {
    const {f, ask} = await worker();
    seedRow(f, "g-2");
    const fields = wrong((await ask()).result.next_cursor.split(".")), got = await ask(fields);
    assert.deepEqual(refusal(got), ENDED, JSON.stringify(fields));
    assert.match(got.next, /without a cursor/);
  }
  const {ask} = await worker(), first = (await ask()).result.next_cursor, [id] = first.split(".");
  for (let i = 0; i < 2; i++) assert.equal((await ask({cursor:first})).ok, true, "the same page can be asked for again");
  await ask();
  assert.deepEqual(refusal(await ask({cursor:first})), ENDED);
  for (const cursor of ["x", 5, id, id + ".-1"]) assert.equal((await ask({cursor})).error, "InvalidRequest");
});

test("without an attached page nothing is read", async () => {
  const {f, grant} = await worker();
  const got = await f.command("page_dom", {grant, tab:7, document:"doc-7", cursor:null, max_chars:1000});
  assert.deepEqual(refusal(got), {ok:false, error:"AttachedPageOnly"});
  assert.equal(f.ran.some(r => r.func === "pageDom"), false);
});

test("a Cancel, the end of the grant, a lost link, a closed tab and time each drop what is held", async () => {
  const ends = {
    cancel:({f}) => f.ctx.TrustyCancel.cancel(7, {x:1, y:1}),
    grant:({f, grant}) => f.end(grant, false),
    link:({f}) => f.ctx.TrustyCancel.reset(),
    tab:({f}) => f.ctx.TrustyCancel.closed(7),
    time:({f}) => { for (const [id, t] of [...f.timers]) if (t.ms === 60000) { f.timers.delete(id); t.fn(); } },
  };
  for (const [name, end] of Object.entries(ends)) {
    const w = await worker(), cursor = (await w.ask()).result.next_cursor;
    await end(w);
    await settle();
    if (name === "cancel") {
      assert.equal((await w.ask({cursor})).error, "UserCancelled");
      w.f.ctx.TrustyCancel.reset();
    }
    if (name === "grant") seedRow(w.f, "g-1");
    const got = await w.ask({cursor});
    assert.equal(got.ok, false, name);
    if (name !== "grant") assert.equal(got.error, "DomReadEnded", name);
    assert.equal(JSON.stringify(got).includes("zz-"), false);
  }
});

test("a handoff drops the giver's held read, and one that is still being made", async () => {
  const w = await worker(), stop = () => w.f.command("page_dom_stop", {grant:w.grant, tab:7});
  const cursor = (await w.ask()).result.next_cursor;
  // Another document in the tab keeps nothing alive either.
  w.t.doc = "doc-8";
  assert.deepEqual(plain(await stop()).result, true);
  w.t.doc = "doc-7";
  assert.deepEqual(refusal(await w.ask({cursor})), ENDED);
  // Under way: the broker gave up on it, and the lease moved.
  let release;
  w.t.byFunc.pageDom = () => new Promise(done => { release = () => done(ok("zz-late")); });
  const inject = w.f.chrome.scripting.executeScript;
  w.f.chrome.scripting.executeScript = async how => {
    const hits = await inject(how);
    return Promise.all(hits.map(async hit => ({...hit, result:await hit.result})));
  };
  void w.ask().catch(() => {});
  await settle();
  void stop();
  await settle();
  release();
  await settle();
  assert.equal(JSON.stringify(w.f.sent).includes("zz-late"), false);
  assert.equal(w.f.sent.at(-1).error, "DomReadEnded");
});

test("a Cancel while the page is read keeps nothing of it", async () => {
  const w = await worker();
  let release;
  w.t.byFunc.pageDom = () => new Promise(done => { release = () => done(ok("zz-late")); });
  const inject = w.f.chrome.scripting.executeScript;
  w.f.chrome.scripting.executeScript = async how => {
    const hits = await inject(how);
    return Promise.all(hits.map(async hit => ({...hit, result:await hit.result})));
  };
  void w.ask();
  await settle();
  w.f.ctx.TrustyCancel.cancel(7, {x:1, y:1});
  release();
  await settle();
  assert.equal(w.f.sent.at(-1).error, "OutcomeUnknown");
  assert.equal(JSON.stringify(w.f.sent).includes("zz-late"), false);
  assert.equal([...w.f.timers.values()].some(t => t.ms === 60000), false, "nothing is held");
});

// Frames of other sites: `hits` stands in for pageFrames, `docs` for pageDom in each document.
async function framed(hits, docs, closed = []) {
  const w = await worker();
  w.f.perms.closed = closed;
  const inject = w.f.chrome.scripting.executeScript;
  w.f.chrome.scripting.executeScript = async how => {
    if (how.func?.name === "pageFrames") {
      return [{frameId:0, documentId:"doc-7", result:{origin:"https://a.test", url:URL_A, root:true, children:[], frames:[], place:""}},
        ...hits.map(([frameId, origin, place]) => ({frameId, documentId:"d" + frameId,
          result:{origin, url:origin + "/", root:true, children:[], frames:[], place}}))];
    }
    if (how.func?.name !== "pageDom") return inject(how);
    const id = how.target.documentIds[0];
    if (!docs[id]) throw new Error("No document with id zz-secret-url");
    return [{frameId:id === "doc-7" ? 0 : 1, documentId:id, result:docs[id]}];
  };
  return w.ask({max_chars:250000});
}

test("a permitted frame of another site is added; a denied or lost one is named", async () => {
  const got = (await framed([[3, "https://b.test", "0"], [4, "https://c.test", "1"], [5, "https://d.test", "2"]],
    {"doc-7":ok("<top>", {frames:["0", "1", "2"]}), d3:ok("<b>zz</b>", {origin:"https://b.test", place:"0"})},
    ["https://c.test"])).result;
  assert.equal(got.html, `<top><!--${got.marker} frame 3 at 0--><b>zz</b><!--${got.marker} end-->`);
  assert.deepEqual(got.frames.map(f => [f.id, f.origin]), [[0, "https://a.test"], [3, "https://b.test"]]);
  assert.deepEqual(got.denied_frames, [{origin:"https://c.test", reason:"no_permission"}, {origin:"https://d.test", reason:"navigated"}]);
  assert.deepEqual(got.missing, [{kind:"frame", count:2}]);
});

test("what each document lacks is summed, and a failed read names no page text", async () => {
  const seen = {closed_shadow:1, size_limit:1, still_loading:1};
  const got = (await framed([[3, "https://b.test", "0"]], {"doc-7":ok("<top>", {seen, frames:["0"]}),
    d3:ok("x", {origin:"https://b.test", place:"0", seen})})).result;
  assert.deepEqual(got.missing, [{kind:"closed_shadow", count:2}, {kind:"still_loading", count:2}, {kind:"size_limit", count:2}]);
  const failed = await framed([], {});
  assert.equal(failed.ok, false);
  assert.equal(JSON.stringify(failed).includes("zz-"), false);
});
