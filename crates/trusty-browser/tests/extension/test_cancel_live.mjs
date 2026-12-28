// #12983: the Cancel button in real Chromium with the shipped extension.
// Why: the fake-Chrome tests cannot show what Chromium hit-tests under the button, which nodes a modal dialog makes
//   inert, whether a page's policy unstyles the button, that a page cannot press or read it, that a real press reaches
//   the worker, or that a rule Chrome dropped is gone.
// What: cancel_overlay.html has the policy `default-src 'none'; style-src 'none'` with Trusted Types. The press is a mouse
//   event sent by the harness, not by the extension; each time runs from just before it to the agent's answer. The
//   reads and clicks under the button are lib/cancel_under.mjs. JavaScript turned off: test_cancel_noscript_live.mjs;
//   what a dialog's own field and handlers see: test_cancel_dialogs_live.mjs. Invented values.
// Not here: a read's forced frame and a tab in the background, since a user cannot press a button they do not see.
// Run: node --test --test-concurrency=1 crates/trusty-browser/tests/extension/test_cancel_live.mjs
// Test: `reads and clicks exactly under the button are the page's, at 100% and 125% zoom and over a dialog`,
//   `neither the page nor its policy can press, read or unstyle the button`,
//   `the user's press ends each kind of work inside 2 s of the press`,
//   `a press works over a dialog, a nested one, one in a closed shadow root, a popover and full screen`,
//   `after the user's press no request of the tab carries the header and its emulation is gone`.
import assert from "node:assert/strict";
import {createServer} from "node:http";
import test from "node:test";
import {BLOCKED, FIXTURE, PAGE, PRELUDE, button, cancelled, capture, cases, handBack, openBar, read, worked} from "./lib/cancel_live.mjs";
import {ASK, HIDE, underButton} from "./lib/cancel_under.mjs";
import {OPEN, sleep, withChromium} from "./lib/chromium.mjs";

test("reads and clicks exactly under the button are the page's, at 100% and 125% zoom and over a dialog", {timeout:180000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const each = cases(t);
    for (const [zoom, kind] of [[1, null], [1.25, null], [1, "dialog"], [1, "nested"]]) {
      await each.run(`zoom ${zoom}, ${kind ?? "the bare page"}`, async () => {
        await run(HIDE, false); // A case that failed can have left the marks off.
        const at = await worked(run, `${url}?${zoom}${kind}`), {tab, document} = at;
        await run("([tab, zoom]) => chrome.tabs.setZoom(tab, zoom)", [tab, zoom]);
        try {
          await openBar(t, run, at, `zoom ${zoom}, ${kind ?? "the bare page"}`);
          if (kind) await run(PAGE, {tab, call:"cover", arg:kind});
          const {home} = await button(run, tab, `${zoom} ${kind}`);
          assert.equal(home, {dialog:"outer", nested:"inner"}[kind] ?? "html");
          await underButton({run, tab, document, zoom});
        } finally { await run("([tab, zoom]) => chrome.tabs.setZoom(tab, zoom)", [tab, 1]); }
      });
    }
    each.end();
  }, {prelude:PRELUDE}));

// All the text the marks draw. The page's window.find finds the banner's, which is accepted because it is the same in
//   every tab: it names no agent, client or site.
const BANNER = "trusty-browser · An agent is working in this tab";
const TEXTS = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => {
  const nodes = document.createTreeWalker(chrome.dom.openOrClosedShadowRoot(trustyOverlay.host), NodeFilter.SHOW_TEXT), out = [];
  while (nodes.nextNode()) if (nodes.currentNode.parentNode.localName !== "style") out.push(nodes.currentNode.data);
  return out;
}}))[0].result`;
test("neither the page nor its policy can press, read or unstyle the button", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const each = cases(t), {tab} = await worked(run, url);
    const at = await button(run, tab, "the bare page");
    await each.run("the policy", async () => {
      assert.deepEqual([at.pointer, at.background], ["auto", "rgb(255, 255, 255)"], JSON.stringify(at));
      assert.ok(at.width > 30, "the page's policy unstyled the button");
    });
    // What the marks say to a screen reader names the work, so the page must not find it; the last text is nowhere.
    const page = "Some text of the page", none = ["Cancel the agent", "Trusty Browser is controlling", "controlling this tab", "zebra quartz 12983"];
    const attack = await run(PAGE, {tab, call:"attack", arg:[BANNER, page, ...none]});
    t.diagnostic(`the page's attack: ${JSON.stringify(attack)}`);
    await each.run("the page's scripts", async () => {
      assert.deepEqual([attack.host, attack.wide, attack.root, attack.text, attack.sent, attack.focused, attack.overlay],
        ["div", true, null, "", false, false, "undefined"], JSON.stringify(attack));
      assert.doesNotMatch(attack.selected.replaceAll("Under Cancel", ""), /Cancel|agent is working/);
    });
    await each.run("window.find", async () => {
      t.diagnostic(`window.find: the banner's constant text is ${attack.finds[BANNER].found ? "found, which is accepted" : "not found"}`);
      assert.deepEqual(await run(TEXTS, tab), [BANNER, "Cancel"], "the marks draw more than their constant text");
      assert.equal(attack.finds[page].found, true, "the search itself");
      for (const text of none) assert.equal(attack.finds[text].found, false, `the page finds: ${text}`);
      for (const [text, {found, selection}] of Object.entries(attack.finds)) assert.equal(selection, found ? text : "", text);
    });
    await each.run("no press", async () => assert.equal(await run(BLOCKED, tab), false, "the page pressed Cancel"));
    each.end();
  }, {prelude:PRELUDE}));

test("the user's press ends each kind of work inside 2 s of the press", {timeout:120000}, async t => {
  // A server that never answers /slow, so the navigation to it has not committed when the user presses.
  let slow = null;
  const server = createServer((req, res) => {
    if (req.url === "/slow") { slow = {closed:false}; res.on("close", () => { slow.closed = true; }); return; }
    res.writeHead(200, {"Content-Type":"text/html"});
    res.end("<title>page</title><body><p style='height:4000px'>ready");
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${server.address().port}`;
  try {
    await withChromium(t, FIXTURE, async browser => {
      const {run} = browser, each = cases(t), other = await run(OPEN, origin + "/other");
      const kinds = {
        "a network capture":(tab, document) => capture(tab, document),
        "a scroll":(tab, document) => ({op:"page_scroll", tab, document, to:"down", ref:null, wait_ms:5000}),
        "a navigation not committed":tab => ({op:"page_navigate", tab, url:origin + "/slow"}),
      };
      for (const [what, ask] of Object.entries(kinds)) await each.run(what, async () => {
        const url = `${origin}/${encodeURIComponent(what)}`, {tab, document} = await worked(run, url);
        await cancelled(t, browser, {ask:ask(tab, document), tab, url, what});
        if (what.startsWith("a navigation")) {
          for (let i = 0; i < 40 && !slow.closed; i++) await sleep(50);
          assert.equal(slow?.closed, true, "the load goes on 2 s after the press");
        }
        await handBack(run, tab);
        assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true, what);
        assert.equal((await run(ASK, {op:"page_reload", tab:other.tab})).ok, true, "another tab was hit");
      });
      each.end();
    }, {prelude:PRELUDE});
  } finally { server.closeAllConnections(); server.close(); }
});

test("a press works over a dialog, a nested one, one in a closed shadow root, a popover and full screen", {timeout:180000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run, press, url} = browser, each = cases(t);
    const homes = {dialog:"outer", nested:"inner", shadow:"hidden", popover:"html", fullscreen:"stage"};
    for (const [kind, home] of Object.entries(homes)) await each.run(kind, async () => {
      const page = `${url}?${kind}`, {tab, document} = await worked(run, page);
      // Opened after the banner, while the work runs.
      const open = async () => {
        if (kind !== "fullscreen") return run(PAGE, {tab, call:"cover", arg:kind});
        await press(page, {x:30, y:305}); // Chrome wants a user's click for full screen.
        await sleep(500);
        const [on] = await run(`tab => chrome.scripting.executeScript({target:{tabId:tab}, func:() => document.fullscreenElement?.id})`, tab);
        assert.equal(on.result, "stage", "no full screen");
      };
      const at = await cancelled(t, browser, {ask:capture(tab, document), tab, url:page, what:kind, before:open});
      assert.equal(at.home, home, kind);
      await handBack(run, tab);
      // Drawn anew while it is open, and back in the page once the page takes it away.
      await read(run, tab);
      assert.equal((await button(run, tab, kind + ", drawn anew")).home, home);
      await run(PAGE, {tab, call:"uncover"});
      const gone = Date.now(), back = await button(run, tab, kind + ", taken away");
      t.diagnostic(`${kind}, taken away: the marks were pressable in ${back.home} after ${Date.now() - gone} ms`);
      // `uncover` keeps #stage, so after full screen the marks are still in it, where a press reaches the button.
      assert.equal(back.home, kind === "fullscreen" ? "stage" : "html");
      assert.equal(await run(BLOCKED, tab), false);
    });
    each.end();
  }, {prelude:PRELUDE}));

const NAME = "x-preview-invented", VALUE = "invented value 12983";
const FETCH = `async tabId => (await chrome.scripting.executeScript({target:{tabId}, world:"MAIN",
  func:async () => (await fetch("/data", {cache:"no-store"})).text()}))[0].result`;
const LEFT = `async tab => ({rules:(await chrome.declarativeNetRequest.getSessionRules()).filter(r => r.condition.tabIds.includes(tab)).length,
  attached:(await chrome.debugger.getTargets()).some(target => target.tabId === tab && target.attached),
  dark:(await chrome.scripting.executeScript({target:{tabId:tab}, func:() => matchMedia("(prefers-color-scheme: dark)").matches}))[0].result})`;

test("after the user's press no request of the tab carries the header and its emulation is gone", {timeout:120000}, async t => {
  const server = createServer((req, res) => {
    res.writeHead(200, {"Content-Type":req.url === "/data" ? "text/plain" : "text/html", "Cache-Control":"no-store"});
    res.end(req.url === "/data" ? req.headers[NAME] ?? "none" : "<title>page</title>ready");
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${server.address().port}`;
  try {
    await withChromium(t, FIXTURE, async browser => {
      const {run} = browser, url = origin + "/page", {tab, document} = await worked(run, url), other = await run(OPEN, origin + "/other");
      const dark = {javascript:true, color_scheme:"dark", width:0, height:0};
      const set = at => run(ASK, {op:"page_headers", tab:at, origin, headers:[{name:NAME, value:VALUE}]});
      for (const at of [tab, other.tab]) {
        const done = await set(at);
        assert.deepEqual(done.result, {active:1}, JSON.stringify(done));
      }
      assert.equal((await run(ASK, {op:"page_emulate", tab, ...dark})).ok, true);
      assert.equal(await run(FETCH, tab), VALUE);
      const before = await run(LEFT, tab);
      assert.ok(before.rules > 0 && before.attached && before.dark, JSON.stringify(before));
      await cancelled(t, browser, {ask:capture(tab, document), tab, url, what:"a capture with headers and emulation"});
      let left;
      for (let i = 0; i < 40; i++) {
        left = await run(LEFT, tab);
        if (!left.rules && !left.attached && !left.dark) break;
        await sleep(50);
      }
      assert.deepEqual(left, {rules:0, attached:false, dark:false}, "left 2 s after the answer");
      assert.equal(await run(FETCH, tab), "none");
      assert.equal(await run(FETCH, other.tab), VALUE, "the other tab lost its header");
      await handBack(run, tab);
      assert.equal((await run(ASK, {op:"page_reload", tab})).ok, true);
      assert.equal(await run(FETCH, tab), "none");
    }, {prelude:PRELUDE});
  } finally { server.close(); }
});
