// The console text rules of the extension (#11213): console_text.js answers the shared table
// tests/fixtures/console_text.json as src/console_text.rs does (src/console_text_tests.rs).
// Run: node --test crates/trusty-browser/tests/js/console_text.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const file = name => readFile(new URL(`../../${name}`, import.meta.url), "utf8");
const ctx = vm.createContext({TextEncoder, URL});
for (const name of ["header_masks.js", "secret_text.js", "netcapture.js", "console_text.js"]) {
  vm.runInContext(await file(`extension/${name}`), ctx);
}
const {TrustyConsoleText:rules, TrustyHeaderMasks:headers} = ctx;
const table = JSON.parse(await file("tests/fixtures/console_text.json"));
// Fewest cases the table may hold, so a table that is not read cannot pass.
const CASES = 182;
const joined = v => typeof v === "string" ? v : v.map(p => Array.isArray(p) ? joined(p[0]).repeat(p[1]) : p).join("");
function masks(values) {
  headers.add("t", values);
  const list = headers.watch();
  headers.remove("t");
  list.end(); // Else a later call's values join this list.
  return list;
}

test("the shared table gives the listed answers", () => {
  assert.ok(table.cases.length >= CASES, `${table.cases.length} cases`);
  const wrong = [];
  for (const c of table.cases) {
    const list = masks(c.headers ?? []), limit = c.limit ?? rules.MAX_TEXT;
    const got = JSON.stringify(rules.clean(joined(c.in), limit, list));
    const want = JSON.stringify(c.out === null ? null : {text:joined(c.out), cut:c.cut === true});
    if (got !== want) { wrong.push(`${c.name}:\n   got ${got}\n  want ${want}`); continue; }
    if (c.out === null) continue;
    const again = rules.clean(joined(c.out), limit, list).text; // The broker reads text already masked.
    if (again !== joined(c.out)) wrong.push(`${c.name}, a second time: ${JSON.stringify(again)}`);
  }
  assert.equal(wrong.length, 0, `${wrong.length} wrong:\n${wrong.join("\n")}`);
});

test("a whole URL field is reduced", () => {
  assert.ok(table.urls.length > 0);
  for (const [raw, want] of table.urls) assert.equal(rules.cleanUrl(joined(raw), masks([])), joined(want));
  assert.equal(rules.cleanUrl("https://a.example/CANARY", masks(["CANARY"])), "https://a.example/[REDACTED]");
});

test("half a surrogate pair hides no token", () => {
  assert.equal(rules.clean("gh" + "p_A1b2C3d4A1\ud800b2C3d4A1b2 ok", 2048, masks([])).text, "[REDACTED] ok");
});

// The page controls this text. A scan of its length squared is 4 billion steps and misses the bound; the best of
//   three runs counts, so a busy machine does not fail it.
test("hostile 64 KiB texts end in bounded time", () => {
  const units = ["a", "-", ".", "1", "4 ", "4-", "%25", "\\", "\"", "'", ":", "/", "?a=", "://", "a://", "https://",
    "eyJ", "eyJaaaaa.", "ghp_", "sk-", "SG.", "token", "token ", "token\"", "token:", "token \"",
    "token]", "key=", "Bearer ", "\x1b", "\x1b]", "\x1b[", "\u200b", "\n", " ", "token\n",
    "-----BEGIN ", "-----BEGIN PRIVATE KEY", "-----END ", "a+", "a/", "/a?", "\u2026", "a-", "[REDACTED]",
    "aaaaaaaa-aaaa-", "\ufe0f", "token\\\"", "a%", "https://a/?"];
  const lists = [masks([]), masks(["a".repeat(8191) + "b", "a a", "%%%%"])];
  for (const unit of units) {
    for (const tail of ["", "!"]) {
      const text = unit.repeat(Math.floor((rules.MAX_RAW - tail.length) / Buffer.byteLength(unit))) + tail;
      for (const list of lists) {
        const quick = [1, 2, 3].some(() => {
          const start = performance.now();
          assert.notEqual(rules.clean(text, rules.MAX_TEXT, list), null);
          return performance.now() - start < 2000;
        });
        assert.ok(quick, `${JSON.stringify(unit)} repeated took over 2 s three times`);
      }
    }
  }
});
