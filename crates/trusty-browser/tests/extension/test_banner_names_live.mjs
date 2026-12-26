// #12983: whose work the banner names, in real Chromium with the shipped extension.
// Why: the fake-Chrome tests cannot show that Chromium's window.find passes over a canvas, that no font of the page is
//   asked for the letters of a name, that a hit test looks the same for every name, or what a screen reader gets.
// What: gives the tab invented names with the broker's own command, tab_mark, and lets a page script try to find, select,
//   measure or infer them. Each check has a control that must succeed, so that a search that never works fails it.
//   With TB_SHOTS=DIR it also writes banner-names.png there, a picture of the marks to look at.
// Run: node --test --test-concurrency=1 crates/trusty-browser/tests/extension/test_banner_names_live.mjs
// Test: `the page cannot find, select or measure the names, and a screen reader gets them`,
//   `a page narrower than the banner cuts the line and leaves the button whole`,
//   `no font of the page is asked for the letters of a name`, `the marks go when the tab is released`.
import assert from "node:assert/strict";
import {writeFile} from "node:fs/promises";
import {createServer} from "node:http";
import {join} from "node:path";
import test from "node:test";
import {FIXTURE, PAGE, PRELUDE, button, cancelled, capture, cases, line, read, worked} from "./lib/cancel_live.mjs";
import {ASK} from "./lib/cancel_under.mjs";
import {sleep, withChromium} from "./lib/chromium.mjs";

const CLIENT = "zebraclient", PROJECT = "quartzfolder";
const mark = async (run, tab, client, project, on = true) => {
  const reply = await run(ASK, {op:"tab_mark", tab, client, project, on});
  assert.equal(reply.ok, true, JSON.stringify(reply));
  await sleep(300); // The drawing is not waited for.
};
// The banner's label, and whether Chrome refuses to read its canvas back; only the extension's world reaches them.
const DRAWN = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
  const root = chrome.dom.openOrClosedShadowRoot(trustyOverlay.host), line = root.querySelector("canvas");
  let refused = null;
  try { line.getContext("2d").getImageData(0, 0, 1, 1); } catch (error) { refused = error.name; }
  return {label:root.querySelector(".banner").getAttribute("aria-label"), refused};
}}))[0].result`;
// Where a page's own hit test meets the marks, and all else it can measure of them.
const MEASURE = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", func:() => {
  const host = document.documentElement.lastElementChild, hits = [];
  for (let y = 0; y < 60; y++) for (let x = 0; x < innerWidth; x++) if (document.elementFromPoint(x, y) === host) hits.push(x + "," + y);
  const {left, top, width, height} = host.getBoundingClientRect();
  return {hits:hits.join(" "), box:[left, top, width, height], scroll:[host.scrollWidth, host.scrollHeight], style:host.style.cssText,
    html:host.outerHTML, animations:document.getAnimations().length, root:host.shadowRoot};
}}))[0].result`;
const TREE = `async tab => {
  await chrome.debugger.attach({tabId:tab}, "1.3");
  try {
    const {nodes} = await chrome.debugger.sendCommand({tabId:tab}, "Accessibility.getFullAXTree");
    const {data} = await chrome.debugger.sendCommand({tabId:tab}, "Page.captureScreenshot", {format:"png"});
    return {names:nodes.map(n => n.name?.value).filter(Boolean), data};
  } finally { await chrome.debugger.detach({tabId:tab}); }
}`;

test("the page cannot find, select or measure the names, and a screen reader gets them", {timeout:90000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run, url} = browser, each = cases(t), {tab} = await worked(run, url);
    await button(run, tab, "the bare page");
    const plain = await line(browser, tab, url);
    await mark(run, tab, CLIENT, PROJECT);
    const named = {...await line(browser, tab, url), ...await run(DRAWN, tab)};
    await each.run("drawn", async () => {
      assert.equal(named.label, `Trusty Browser is controlling this tab · ${CLIENT} is working in ${PROJECT}`);
      // The page's policy allows no style and no image. The user sees the names all the same.
      assert.equal(named.refused, "SecurityError", "Chrome lets the canvas be read back");
      assert.ok(plain.pixels > 300 && named.pixels > 300, `${plain.pixels} and ${named.pixels} pixels`);
      assert.notEqual(named.png, plain.png);
    });
    await each.run("search and selection", async () => {
      const control = "Some text of the page", none = [CLIENT, PROJECT, CLIENT.slice(0, 4), PROJECT.slice(-6), "controlling this tab"];
      const seen = await run(PAGE, {tab, call:"attack", arg:[control, ...none]});
      assert.equal(seen.finds[control].found, true, "the search itself");
      for (const text of none) assert.deepEqual([seen.finds[text].found, seen.finds[text].selection], [false, ""], `the page finds: ${text}`);
      assert.doesNotMatch(seen.selected + seen.text, /zebra|quartz/);
    });
    await each.run("a screen reader", async () => {
      const {names, data} = await run(TREE, tab);
      if (process.env.TB_SHOTS) await writeFile(join(process.env.TB_SHOTS, "banner-names.png"), Buffer.from(data, "base64"));
      assert.ok(names.some(n => n.includes(CLIENT) && n.includes(PROJECT)), "the label does not reach the accessibility tree");
    });
    await sleep(1000); // The debugger's bar is gone, and the page has its size again.
    await each.run("size and place", async () => {
      const looks = [];
      for (const [client, project] of [[CLIENT, PROJECT], ["a", "b"], ["W".repeat(64), "W".repeat(64)], [null, null], ["<b>x</b>", "\u05e2\u05d1\u05e8\u05d9\u05ea"]]) {
        await mark(run, tab, client, project);
        const {last, width} = await line(browser, tab, url);
        assert.ok(last < width - 1, `drawn past the line: ${client}`);
        looks.push(await run(MEASURE, tab));
      }
      assert.ok(looks[0].hits.length > 100, "the hit test never met the button");
      assert.deepEqual([looks[0].animations, looks[0].root], [0, null]);
      for (const look of looks) assert.deepEqual(look, looks[0]);
    });
    each.end();
  }, {prelude:PRELUDE}));

test("a page narrower than the banner cuts the line and leaves the button whole", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run} = browser, url = browser.url + "?narrow", {tab, document} = await worked(run, url);
    const set = await run(ASK, {op:"page_emulate", tab, javascript:true, color_scheme:null, width:300, height:600});
    assert.equal(set.ok, true, JSON.stringify(set));
    await mark(run, tab, CLIENT, PROJECT);
    const at = await button(run, tab, "a narrow page"), {box} = await line(browser, tab, url);
    t.diagnostic(`narrow page: button ${JSON.stringify(at)}, line ${JSON.stringify(box)}`);
    assert.ok(box.width > 100 && box.x >= 0 && box.x + box.width <= at.left, "the line and the button overlap");
    assert.ok(at.width > 40 && at.left + at.width <= 300, "the button is cut");
    await cancelled(t, browser, {ask:capture(tab, document), tab, url, what:"a narrow page"});
  }, {prelude:PRELUDE}));

test("no font of the page is asked for the letters of a name", {timeout:60000}, async t => {
  // A face for each letter: Chrome loads one only when that letter is drawn in its family.
  const letters = [..."abcdefghijklmnopqrstuvwxyz"], asked = [];
  const families = ["system-ui", "sans-serif", "-apple-system", "BlinkMacSystemFont", "probe"];
  const faces = families.flatMap((family, n) => letters.map(letter => `@font-face { font-family: "${family}"; src: url(/font/${n}/${letter});
    unicode-range: U+${letter.charCodeAt(0).toString(16)}; }`)).join("");
  const server = createServer((req, res) => {
    if (req.url.startsWith("/font/")) { asked.push(req.url); res.writeHead(404); res.end(); return; }
    res.writeHead(200, {"Content-Type":"text/html"});
    res.end(`<title>page</title><style>${faces}</style><p style="font-family: probe">hi`);
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  try {
    await withChromium(t, FIXTURE, async ({run}) => {
      const {tab} = await worked(run, `http://127.0.0.1:${server.address().port}/page`);
      await mark(run, tab, CLIENT, PROJECT);
      assert.match((await run(DRAWN, tab)).label, /zebraclient/);
      await sleep(1000);
      assert.deepEqual([...new Set(asked)].sort(), ["/font/4/h", "/font/4/i"], "the page's own text is the control");
    }, {prelude:PRELUDE});
  } finally { server.closeAllConnections(); server.close(); }
});

test("the marks go when the tab is released", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const {tab} = await worked(run, url), HOSTS = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab},
      func:() => [Boolean(globalThis.trustyOverlay), document.documentElement.lastElementChild.localName]}))[0].result`;
    await mark(run, tab, CLIENT, PROJECT);
    assert.deepEqual(await run(HOSTS, tab), [true, "div"]);
    await mark(run, tab, null, null, false);
    assert.deepEqual(await run(HOSTS, tab), [false, "body"]);
    // The next work without names, as with an older broker, shows none.
    await read(run, tab);
    assert.doesNotMatch((await run(DRAWN, tab)).label, /zebra|quartz/);
  }, {prelude:PRELUDE}));
