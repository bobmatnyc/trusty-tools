// #13580: the text masks of page_capture_network in the extension: netcapture.js answers the shared table
// tests/fixtures/secret_text.json as src/pages_netcap_scan.rs does (src/pages_netcap_text_tests.rs).
// Run: node --test crates/trusty-browser/tests/js/secret_text.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const at = name => new URL(`../../${name}`, import.meta.url);
const ctx = vm.createContext({TextEncoder, URL});
for (const name of ["header_masks.js", "secret_text.js", "netcapture.js"]) {
  vm.runInContext(await readFile(at(`extension/${name}`), "utf8"), ctx);
}
const cap = ctx.TrustyNetCapture;
const table = JSON.parse(await readFile(at("tests/fixtures/secret_text.json"), "utf8"));
// Fewest cases each group may hold, so a table that is not read cannot pass.
const GROUPS = {mask:73, keep:20, hidden:7, older:8, json:6, urls:4};
const joined = v => typeof v === "string" ? v : v.map(joined).join("");
const body = text => cap.maskBody(text, "application/json").body;
const nested = v => JSON.stringify({state:JSON.stringify({note:v, n:"x"})});

test("the shared text table gives the listed answers", () => {
  const bad = [];
  function check(name, text, want) {
    for (const [place, got, out] of [["text", cap.scrubText(text), want], ["a second time", cap.scrubText(want), want],
      ["body", body(JSON.stringify({note:text})), JSON.stringify({note:want})], ["nested", body(nested(text)), nested(want)]]) {
      if (got !== out) bad.push(`${name}, ${place}:\n   got ${JSON.stringify(got)}\n  want ${JSON.stringify(out)}`);
    }
  }
  for (const [group, least] of Object.entries(GROUPS)) assert.ok(table[group].length >= least, group);
  for (const c of table.mask) check(`${c.row}: ${c.name}`, joined(c.in), joined(c.out));
  for (const text of table.keep) check(`keep ${text}`, text, text);
  assert.equal(bad.length, 0, `${bad.length} wrong:\n${bad.join("\n")}`);
});

test("the shared text table hides each listed value", () => {
  const bad = [];
  for (const [text, value] of table.hidden.map(pair => pair.map(joined))) {
    assert.ok(text.includes(value), text);
    const answers = [cap.scrubText(text), body(JSON.stringify({note:text})), body(nested(text))];
    if (text.startsWith("https://")) answers.push(cap.maskUrl(text));
    bad.push(...answers.filter(got => got.includes(value)));
  }
  assert.deepEqual(bad, []);
});

// Why: the extension hides what these rules hide after its own older ones, so its copy must not drift.
test("the shared text table gives the listed answers of the older rules", () => {
  const answers = table.older.map(([raw, want]) => [cap.brokerText(joined(raw)), joined(want)]);
  assert.deepEqual(answers.filter(([got, want]) => got !== want), []);
});

test("the shared text table gives the listed bodies and URLs", () => {
  const answers = [...table.json.map(([raw, want]) => [body(joined(raw)), joined(want)]),
    ...table.urls.map(([raw, want]) => [cap.maskUrl(joined(raw)), joined(want)])];
  assert.deepEqual(answers.filter(([got, want]) => got !== want), []);
});

// The page controls this text. A scan of its length squared is 4 billion steps and misses the bound; the best of
//   three runs counts, so a busy machine does not fail it.
test("hostile texts end in bounded time", () => {
  const units = ["a", "-", ".", "1", "4 ", "4-", "%25", "\\", "\"", "'", ":", "/", "?a=", "&", "&a", "://", "a://",
    "https://", "eyJ", "eyJaaaaa.", "ghp_", "sk-", "SG.", "npm_", "token", "token ", "token\"", "token:", "token=",
    "token=&", "token \"", "token \\\"", "token]", "key=", "key ", "Bearer ", "Basic '", "\n", " ", "token\n",
    "-----BEGIN ", "-----BEGIN PRIV" + "ATE KEY", "-----END ", "a+", "a/", "aA", "\u2026", "a-", "[REDACTED]",
    "aaaaaaaa-aaaa-", "token\\\"", "https://a/?", "https://a ", "a[a]", "Bearer token=", "Bearer token:", "key=key", "token\"a", "token='", "token=\"", "key=a://"];
  function quick(unit, size, bound) {
    for (const tail of ["", "!"]) {
      const text = unit.repeat(Math.floor(size / unit.length)) + tail;
      const done = [1, 2, 3].some(() => {
        const start = performance.now();
        cap.scrubText(text);
        return performance.now() - start < bound;
      });
      assert.ok(done, `${JSON.stringify(unit)} repeated to ${size} took over ${bound} ms three times`);
    }
  }
  for (const unit of units) quick(unit, 64 * 1024, 2000);
  for (const unit of ["4 ", "token ", "key ", "aA", "https://a "]) quick(unit, 2 * 1024 * 1024, 20000);
});
