// What a capture hides of the active extra request headers (#14102). The shipped netcapture.js runs in the worker of
// lib/headers_worker.mjs; the last test pins its real output, which `src/pages_netcap_masks_tests.rs` passes
// through the broker's own check. Invented values.
// Run: node --test crates/trusty-browser/tests/extension/test_header_masks.mjs
//   UPDATE=1 rewrites tests/fixtures/header_capture.json.
import assert from "node:assert/strict";
import {readFile, writeFile} from "node:fs/promises";
import test from "node:test";
import {NAME, connected, plain} from "./lib/headers_worker.mjs";

const MASK = "[REDACTED]";
const WORDS = "CANARY one two", PUNCT = "p4ss,Zx9&Qr";
const FIXTURE = new URL("../fixtures/header_capture.json", import.meta.url);

// A worker's masks holding `values`, for one string.
async function masks(values, options) {
  const w = await connected(options);
  w.ctx.TrustyHeaderMasks.add(7, values);
  return w.ctx.TrustyHeaderMasks.watch();
}
// One request whose response, URL, headers and status text all echo `value`.
const echo = (value, n = 1) => fire => {
  const requestId = "r" + n, enc = encodeURIComponent(value);
  const at = {tabId:7};
  fire(at, "Network.requestWillBeSent", {requestId, timestamp:10, type:"XHR", request:{method:"POST",
    url:`https://app.example.test/v1/${enc}/x?token=${value}&q=${enc}&r=${enc.replaceAll("%20", "+")}`,
    headers:{[NAME]:value, Referer:`https://app.example.test/?token=${value}`, "Content-Type":"application/json"},
    postData:JSON.stringify({sent:`token=${value}`})}});
  fire(at, "Network.responseReceived", {requestId, type:"XHR", response:{status:200, statusText:`Hello ${value}`,
    mimeType:"application/json", headers:{"X-Echo":`password=${value}; ok`, "X-Bearer":`Bearer ${value}`}}});
  fire(at, "Network.loadingFinished", {requestId, timestamp:10.2, encodedDataLength:10});
};
const bodyOf = value => JSON.stringify({text:`secret=${value}, ok`, [`k ${value}`]:1, plain:"kept",
  inner:JSON.stringify({deep:value, more:JSON.stringify([value])})});
const FRAME = {tab:7, document:"D1", window_ms:500, until:"window", include_bodies:true, url_filter:"/v1/",
  max_body_bytes:2097152, reload:false};
// Captures `value` while it is active; `during` runs inside the window. Answers the entries.
async function capture(value, {options, during, headers = [{name:NAME, value}], traffic = echo(value), body = bodyOf(value)} = {}) {
  const w = await connected(options);
  if (headers) assert.equal((await w.set(7, headers)).ok, true);
  w.body = body;
  w.traffic = traffic;
  const run = w.send("page_capture_network", {...FRAME, window_ms:during ? 5000 : 500});
  if (during) { await w.pass(100); await during(w); }
  const done = await run;
  assert.equal(done?.ok, true, JSON.stringify(done));
  const got = await w.send("page_capture_fetch", {tab:7, capture:done.result.capture, from:0, offset:0});
  return got.result.entries;
}
const pieces = value => value.split(/[ ,&]/);
function clean(entries, value) {
  const text = JSON.stringify(entries);
  for (const piece of pieces(value)) assert.ok(!text.includes(piece), `${piece} left in ${text}`);
}

test("the value is found in each spelling the broker knows", async () => {
  const value = 'CANARY 14102/a+b%"q\\z';
  const m = await masks([value]);
  const url = encodeURIComponent(value), json = JSON.stringify(value).slice(1, -1);
  const layer = t => JSON.stringify(t).slice(1, -1);
  const all = [...value], unit = c => "\\u00" + c.charCodeAt(0).toString(16).padStart(2, "0");
  for (const [name, text] of Object.entries({raw:value, percent:url, lower:url.replace(/%../g, h => h.toLowerCase()),
    plus:url.replaceAll("%20", "+"), twice:url.replaceAll("%", "%25"), thrice:url.replaceAll("%", "%2525"), json,
    slash:json.replaceAll("/", "\\/"), units:all.map(unit).join(""), upper:all.map(c => unit(c).replace(/..$/, h => h.toUpperCase())).join(""),
    two:layer(json), three:layer(layer(json))})) {
    assert.equal(m.text(`a=${text}&b`), `a=${MASK}&b`, name);
  }
  // A quote four layers deep; more is outside the contract.
  const quote = await masks(['x"y']);
  assert.equal(quote.text(layer(layer(layer(layer('x"y'))))), MASK);
  for (const [value, text, want] of [["aab", "aab-aaab", `${MASK}-a${MASK}`], ["aab", "café aa", "café aa"], ["o", "%6", "%6"],
    ["o", "\\u00", "\\u00"]]) assert.equal((await masks([value])).text(text), want);
  assert.equal((await masks(["abc", "abc-tail"])).text("abc-tail abc"), `${MASK} ${MASK}`);
});

test("the part after an authorization scheme is masked alone", async () => {
  for (const scheme of ["apikey", "Basic", "BEARER", "Digest", "DPoP", "Token"]) {
    const m = await masks([`${scheme}  tail-14102`]);
    assert.equal(m.text("x tail-14102 y"), `x ${MASK} y`, scheme);
  }
  assert.equal((await masks(["Other tail-14102"])).text("tail-14102"), "tail-14102");
});

for (const value of [WORDS, PUNCT, `Bearer ${WORDS}`]) {
  test(`a capture masks ${value} before its own rules cut it`, async () => {
    const entries = await capture(value);
    clean(entries, value.replace("Bearer ", ""));
    const [e] = entries;
    assert.equal(e.status_text, `Hello ${MASK}`);
    assert.equal(e.request_headers[NAME], MASK);
    assert.deepEqual(plain(JSON.parse(e.response_body)), {text:`secret=${MASK}, ok`, [`k ${MASK}`]:1, plain:"kept",
      inner:JSON.stringify({deep:MASK, more:JSON.stringify([MASK])})});
    assert.deepEqual(JSON.parse(e.request_body), {sent:`token=${MASK}`});
  });
}

// Each place the value is masked first; without it a piece of the value reaches the output.
for (const [where, from, to] of [
  ["the URL", "maskUrl(masks.text(e.url))", "maskUrl(e.url)"],
  ["the headers", "const text = masks.text(value);", "const text = String(value);"],
  ["the status text", "status_text:hide(e.status_text)", "status_text:e.status_text ?? null"],
  ["the bodies", "if (!masks.empty()) {", "if (false) {"]]) {
  test(`the mask of ${where} is needed`, async () => {
    let hit = false;
    const patch = (name, text) => {
      if (name !== "netcapture.js") return text;
      hit = text.includes(from);
      return text.replace(from, to);
    };
    const entries = await capture(WORDS, {options:{patch}});
    assert.ok(hit);
    assert.throws(() => clean(entries, WORDS), /left in/);
  });
}

test("a value stays masked until the capture ends, cleared or replaced, and a later one is learned", async () => {
  clean(await capture(WORDS, {during:async w => {
    assert.deepEqual((await w.clear()).result, {active:0});
    echo(WORDS, 2)(w.chrome.debugger.onEvent.fire);
  }}), WORDS);
  clean(await capture(WORDS, {traffic:() => {}, during:async w => {
    await w.set(7, [{name:"X-New", value:"other"}]);
    echo(WORDS)(w.chrome.debugger.onEvent.fire);
  }}), WORDS);
  // Another tab's set while the capture runs.
  clean(await capture(PUNCT, {headers:null, traffic:() => {}, during:async w => {
    assert.equal((await w.set(8, [{name:NAME, value:PUNCT}])).ok, true);
    echo(PUNCT)(w.chrome.debugger.onEvent.fire);
  }}), PUNCT);
});

test("after the clear a new capture masks nothing of it", async () => {
  const w = await connected();
  await w.set(7, [{name:NAME, value:WORDS}]);
  await w.clear();
  assert.equal(w.ctx.TrustyHeaderMasks.watch().empty(), true);
});

test("a parsed body stays JSON: numbers, repeated keys and long numbers", async () => {
  const body = async (text, value) => (await capture(value, {body:text, traffic:echo("nothing")}))[0].response_body;
  assert.equal(await body('{"n":1234,"m":12345,"s":"a1234b"}', "1234"),
    `{"n":"${MASK}","m":"${MASK}5","s":"a${MASK}b"}`.replace(`"${MASK}5"`, "12345"));
  // Parsing drops the first of a repeated key, so the raw text must not be handed over.
  assert.equal(await body(`{"a":"${WORDS}","a":"x"}`, WORDS), '{"a":"x"}');
  // Untouched text keeps every digit.
  assert.equal(await body('{"id":12345678901234567890}', WORDS), '{"id":12345678901234567890}');
});

test("a page cannot make a scan run long", async () => {
  const big = 4 * 1024 * 1024;
  const m = await masks(['x"\\%y one', "aab"]);
  for (const text of ["\\".repeat(big), "%25".repeat(big / 3), "%".repeat(big), "a".repeat(big), "x\\".repeat(big / 2)]) {
    const began = performance.now(), out = m.text(text);
    assert.ok(out === text || out === MASK);
    // Far above a real run (under a second), far below an unbounded one.
    assert.ok(performance.now() - began < 20000, text.slice(0, 6));
  }
  // Past the step limit the whole text goes, never an unmasked one.
  const patch = (name, text) => text.replace("MAX_WORK = 40e6", "MAX_WORK = 50");
  assert.equal((await masks(["aab"], {patch})).text("a".repeat(100)), MASK);
});

// #14899: `matchEnd` has a short path for plain characters. `CAP` stands in for MAX_WORK, so an equal answer at every
//   cap means an equal step count.
test("the short path answers as the general one does, at every step limit", async () => {
  const swap = (text, from, to) => { assert.equal(text.split(from).length, 2, from); return text.replace(from, to); };
  const scanner = async general => (await connected({patch:(name, text) => {
    if (name !== "header_masks.js") return text;
    const capped = swap(text, "{left:MAX_WORK}", "{left:globalThis.CAP}");
    return general ? swap(capped, "reached.length === 1", "false") : capped;
  }})).ctx;
  const short = await scanner(false), general = await scanner(true);
  const cases = [
    ["aab", "aaaa aab aa"], ["one two", "z one two one+two one%20two one%2520two one\\u0020two on"],
    ["5% x", "5% x 5%25 x 5%25+x %35% x 5%"], ['a"\\b', 'a"\\b a\\"\\\\b a\\u0022%5Cb a"\\'], ["a+b", "a+b a b a%2Bb a+"],
    ["one two", "z one two"], ["one two", "z one tw"], ["one two", "z one two%"], ["one two", "z one\\"],
  ];
  for (const [value, text] of cases) {
    const out = [short, general].map(ctx => {
      ctx.TrustyHeaderMasks.add(7, [value]);
      const list = ctx.TrustyHeaderMasks.watch();
      ctx.TrustyHeaderMasks.remove(7);
      list.end();
      return Array.from({length:400}, (_, cap) => { ctx.CAP = cap; return list.text(text); });
    });
    assert.deepEqual(out[0], out[1], text);
    assert.equal(out[0][0], MASK); // The sweep starts past the limit and ends short of it.
    assert.notEqual(out[0].at(-1), MASK);
  }
});

test("the pinned output for the broker is what the extension sends", async () => {
  const out = {};
  for (const value of [WORDS, PUNCT]) out[value] = await capture(value);
  if (process.env.UPDATE) await writeFile(FIXTURE, JSON.stringify(out, null, 1) + "\n");
  assert.deepEqual(plain(out), JSON.parse(await readFile(FIXTURE, "utf8")));
});
