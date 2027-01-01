// #14814: the full DOM of an attached page, against real Chromium.
// Why: whether an injected function enters closed shadow roots, a form whose fields hide its properties, or a frame of
//   another site can only be seen in Chrome.
// What: a page with attributes, late nodes, both kinds of shadow root, secret fields and three frames is read in small
//   pages under its pin. The frame of another site is in the read only with permission, and is counted without it.
//   Invented values only.
// Run: node --test crates/trusty-browser/tests/extension/test_page_dom.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {PRELUDE} from "./lib/cancel_live.mjs";
import {ASK} from "./lib/cancel_under.mjs";
import {OPEN, withChromium} from "./lib/chromium.mjs";

const TOP = port => `<!doctype html><html lang="en"><head><title>Synthetic</title></head><body data-zz="attr &amp; 1">
<!-- zz-comment --><form id="form"><input name="firstChild"><input name="attributes"><p>zz-in-form</p>
<input id="pass" type="password" autocomplete="current-password"><input id="box" type="checkbox"></form>
<div id="open"></div><div id="closed"></div><template><b>zz-template</b></template><p hidden>zz-hidden</p>
<iframe srcdoc="<p>zz-same-origin</p>"></iframe><iframe src="http://localhost:${port}/child"></iframe>
<script>
  document.getElementById("open").attachShadow({mode:"open"}).innerHTML = "<i>zz-open</i>";
  const root = document.getElementById("closed").attachShadow({mode:"closed"});
  root.innerHTML = "<i>zz-closed</i><div></div>";
  root.querySelector("div").attachShadow({mode:"closed"}).innerHTML = "<u>zz-deep</u>";
  document.getElementById("pass").value = "zz-password";
  document.getElementById("box").checked = true;
  const late = document.createElement("em");
  late.textContent = "zz-late \\u00e9\\u{1f600}";
  document.body.append(late);
  window.change = () => { late.textContent = "zz-changed"; };
</script></body></html>`;
const CHILD = `<!doctype html><p>zz-other-site</p><script>document.body.attachShadow({mode:"closed"}).innerHTML = "zz-child-closed<slot></slot>";</script>`;
const serve = (req, res) => {
  res.writeHead(200, {"Content-Type":"text/html; charset=utf-8"});
  res.end(req.url === "/child" ? CHILD : TOP(req.headers.host.split(":")[1]));
};
const HERE = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => location.href}))
  .map(hit => ({document:hit.documentId, url:hit.result}))[0]`;
const PAGE = `async ({tab, what}) => { await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[what],
  func:what => { if (what === "change") change(); else history.pushState({}, "", what); }}); }`;

// Every page of one read; `between` runs after the first.
async function whole(ask, max_chars, between = async () => {}) {
  const pages = [];
  let cursor = null;
  do {
    const got = await ask({cursor, max_chars});
    assert.equal(got.ok, true, JSON.stringify(got).slice(0, 400));
    pages.push(got.result);
    if (pages.length === 1) await between();
    cursor = got.result.next_cursor;
  } while (cursor);
  return {html:pages.map(p => p.html).join(""), last:pages.at(-1), pages};
}
const chromium = (name, hosts, body) => test(name, {timeout:120000}, t => withChromium(t, null, async ({run, url}) => {
  const {tab} = await run(OPEN, url), pin = await run(HERE, tab);
  const ask = fields => run(ASK, {op:"page_dom", tab, document:pin.document, pin, ...fields});
  await body({ask, pin, page:what => run(PAGE, {tab, what})});
}, {serve, hosts, prelude:PRELUDE}));

chromium("the whole page is read in pages, closed roots, secret values and a permitted frame included",
  ["http://127.0.0.1/*", "http://localhost/*"], async ({ask, page}) => {
    const {html, last, pages} = await whole(ask, 1000, () => page("change"));
    assert.ok(pages.length > 2, "several pages");
    for (const part of ['data-zz="attr &amp; 1"', "zz-comment", "zz-in-form", "zz-open", "zz-closed", "zz-deep", "zz-template",
      "zz-hidden", "zz-same-origin", "zz-other-site", "zz-child-closed", "zz-late \u00e9\u{1f600}",
      `${last.marker}-value="zz-password"`, `${last.marker}-checked="true"`]) assert.ok(html.includes(part), part + "\n" + html);
    assert.equal(html.includes("<em>zz-changed"), false, "a change between two pages is in none");
    assert.equal(html.includes("trusty"), false, "nor is the extension's own banner");
    assert.deepEqual([last.missing, last.denied_frames, last.frames.length], [[], [], 2]);
    assert.equal(html.length, last.total);
    assert.ok((await whole(ask, 250000)).html.includes("<em>zz-changed"));
  });

chromium("a frame without permission is named and counted, and its content is not in the read", ["http://127.0.0.1/*"],
  async ({ask}) => {
    const {html, last} = await whole(ask, 250000);
    assert.equal(html.includes("zz-other-site"), false);
    assert.ok(html.includes(`<!--${last.marker} other frame at 1-->`), html);
    assert.deepEqual(last.missing, [{kind:"frame", count:1}]);
    assert.deepEqual(last.denied_frames.map(d => d.reason), ["no_permission"]);
  });

chromium("another address between two pages ends the read", ["http://127.0.0.1/*"], async ({ask, pin, page}) => {
  const first = await ask({cursor:null, max_chars:1000});
  await page("/#/two");
  const moved = await ask({cursor:first.result.next_cursor, max_chars:1000});
  assert.deepEqual([moved.ok, moved.error], [false, "DocumentChanged"], JSON.stringify(moved));
  assert.equal(JSON.stringify(moved).includes("zz-"), false);
  await page(pin.url);
  assert.equal((await ask({cursor:first.result.next_cursor, max_chars:1000})).error, "DomReadEnded");
});
