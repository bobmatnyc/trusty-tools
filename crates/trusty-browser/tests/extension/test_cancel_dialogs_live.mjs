// #12983: the marks inside a page's own dialog, in real Chromium: what the dialog's field and handlers notice, what a
// read reports, and that a press on Cancel arrives.
// Why: the marks become a child of the dialog and a press goes through it, which a stand-in page cannot judge.
// Run: node --test --test-concurrency=1 crates/trusty-browser/tests/extension/test_cancel_dialogs_live.mjs
// Test: `a half-typed field keeps its focus, value and selection when the marks move into its dialog`,
//   `one press cancels once and reaches no page element, however the page closes its dialog`,
//   `a double-click cancels once and its second press reaches no page element`,
//   `a finger cancels once, and marks whose press never ends go within 6 s`,
//   `reads in a dialog inside a shadow root are the same with and without the marks`,
//   `an element slotted under the button in a shadow dialog is not covered and takes the agent's click`,
//   `a dialog the agent's own click opened is read, clicked and cancelled`.
import assert from "node:assert/strict";
import test from "node:test";
import {FIXTURE, PAGE, PRELUDE, button, cancelled, capture, cases, handBack, openBar, read, worked} from "./lib/cancel_live.mjs";
import {ASK, BUTTON, HIDE, PLACE, SEEN, underButton} from "./lib/cancel_under.mjs";
import {sleep, withChromium} from "./lib/chromium.mjs";

const HALF = {open:true, focused:true, value:"half typed", selection:[2, 6], seen:[], landed:[]};

test("a half-typed field keeps its focus, value and selection when the marks move into its dialog", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run, url} = browser, {tab, document} = await worked(run, url), state = () => run(PAGE, {tab, call:"draftState"});
    await run(PAGE, {tab, call:"draft"});
    assert.equal((await button(run, tab, "the draft")).home, "draft");
    assert.deepEqual(await state(), HALF, "the move");
    await read(run, tab);
    assert.deepEqual(await state(), HALF, "an op");
    await cancelled(t, browser, {ask:capture(tab, document), tab, url, what:"a draft"});
    await sleep(500); // The marks go after the answer.
    assert.equal(await run(BUTTON, tab), null, "the marks stay after the Cancel");
    assert.deepEqual(await state(), HALF, "the press and the end of the marks");
  }, {prelude:PRELUDE}));

// The press lands outside the dialog's box, since the banner is at the page's edge. `page`: the fixture's function;
//   `open`: whether the dialog stays open. It hears nothing of the press unless it listens at the window.
const CLOSERS = [["any", "the browser's light dismiss", "draft", true], ["click", "a click outside it", "own", true],
  ["mousedown", "a mousedown outside it", "own", true], ["pointerdown", "a pointerdown outside it", "own", true],
  ["mousedown", "a mousedown at the window", "draft", false], ["pointerdown", "a pointerdown at the window", "draft", false],
  ["remove pointerdown", "a pointerdown, by removing it", "draft", false],
  ["swallow pointerdown", "nothing, in a page that swallows each pointerdown", "draft", true]];
test("one press cancels once and reaches no page element, however the page closes its dialog", {timeout:180000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run} = browser, each = cases(t);
    for (const [closes, how, page, open] of CLOSERS) await each.run(`closes on ${how}`, async () => {
      const url = `${browser.url}?${encodeURIComponent(how)}`, {tab, document} = await worked(run, url);
      await cancelled(t, browser, {ask:capture(tab, document), tab, url, what:how, how:{held:200},
        before:() => run(PAGE, {tab, call:page, arg:closes})});
      await sleep(500); // The marks go at the latest 500 ms after the release.
      const state = await run(PAGE, {tab, call:"draftState"});
      t.diagnostic(`${how}: ${JSON.stringify(state)}`);
      assert.deepEqual([state.open, state.value, state.landed], [open, "half typed", []], "what the press did to the page");
      assert.equal(await run(BUTTON, tab), null, "the marks stay after the press");
      await handBack(run, tab);
    });
    each.end();
  }, {prelude:PRELUDE}));

// `gap`: from the first release to the second press. The page's own button lies under Cancel. `free`: the page closes the
//   dialog under the press, and Chrome then gives it the second one; the run prints what arrived.
const TWICE = [[null, 0], [null, 120], [null, 350], ["shadow", 120], [null, 120, {zoom:1.25}], ["full screen", 120], ["reopens", 120, {free:true}]];
const LANDED = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", func:() => landed}))[0].result`;
const CLEAR = `async tab => { await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", func:() => { landed.length = 0; }}); }`;
test("a double-click cancels once and its second press reaches no page element", {timeout:180000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run, press} = browser, each = cases(t);
    for (const [kind, gap, {zoom = 1, free = false} = {}] of TWICE) await each.run(`${kind ?? "the bare page"}, ${gap} ms, zoom ${zoom}`, async () => {
      const url = `${browser.url}?${encodeURIComponent(kind)}${gap}${zoom}`, {tab, document} = await worked(run, url);
      await run("([tab, zoom]) => chrome.tabs.setZoom(tab, zoom)", [tab, zoom]);
      if (zoom !== 1) await sleep(500);
      const under = async () => {
        if (kind === "full screen") { await press(url, {x:30, y:305}); await sleep(500); }
        else if (kind === "reopens") await run(PAGE, {tab, call:"reopen"});
        else if (kind) await run(PAGE, {tab, call:"cover", arg:kind});
        const {x, y} = await button(run, tab, "before the press");
        // In a closed root the page's button cannot be placed from outside; the click then lands on the dialog's side.
        await run(PLACE, {tab, id:"target", x, y});
        await run(CLEAR, tab);
      };
      const at = await cancelled(t, browser, {ask:capture(tab, document), tab, url, what:`${gap} ms`, how:{twice:gap}, before:under});
      await sleep(600);
      assert.equal(await run(BUTTON, tab), null, "the marks stay after the double-click");
      const reached = await run(LANDED, tab);
      t.diagnostic(`${kind ?? "the bare page"}, ${gap} ms, zoom ${zoom}: the page got ${JSON.stringify(reached)}`);
      if (!free) assert.deepEqual(reached, [], "the second press reached the page");
      // The control: the same press, once the marks are gone, does reach it.
      await press(url, at);
      await sleep(300);
      assert.equal((await run(LANDED, tab)).length, reached.length + 1, "nothing of the page lies there");
      await run("([tab, zoom]) => chrome.tabs.setZoom(tab, zoom)", [tab, 1]);
      await handBack(run, tab);
    });
    each.end();
  }, {prelude:PRELUDE}));

test("a finger cancels once, and marks whose press never ends go within 6 s", {timeout:90000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run} = browser, each = cases(t);
    for (const [what, how] of [["a finger", {touch:true}], ["a press without an end", {held:null}]]) await each.run(what, async () => {
      const url = `${browser.url}?${encodeURIComponent(what)}`, {tab, document} = await worked(run, url);
      await cancelled(t, browser, {ask:capture(tab, document), tab, url, what, how});
      const began = Date.now();
      let left = await run(BUTTON, tab);
      if (how.held === null) assert.notEqual(left, null, "the marks go while the button is held");
      while (left && Date.now() - began < 6000) { await sleep(100); left = await run(BUTTON, tab); }
      t.diagnostic(`${what}: the marks ${left ? "stay" : "were gone"} ${Date.now() - began} ms after the answer`);
      assert.equal(left, null);
      await handBack(run, tab);
    });
    each.end();
  }, {prelude:PRELUDE}));

test("reads in a dialog inside a shadow root are the same with and without the marks", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const each = cases(t);
    for (const kind of ["shadow", "open shadow"]) await each.run(kind, async () => {
      await run(HIDE, false);
      const {tab, document} = await worked(run, `${url}?${encodeURIComponent(kind)}`);
      await run(PAGE, {tab, call:"cover", arg:kind});
      const rounds = [];
      for (const off of [false, true]) {
        await run(HIDE, off);
        const base = {tab, document}, find = {role:null, name:null, text:null, within_ref:null, limit:10};
        const answers = [];
        for (const ask of [{op:"page_read", scope_ref:null, max_chars:50000, viewport_only:false, include_text:true},
          {op:"page_find", ...find, role:"button"}, {op:"page_find", ...find, name:"Under Cancel"}, {op:"page_find", ...find, role:"dialog"},
          // #12777: nor do the marks show in an answer that names each entry's class and id.
          {op:"page_read", scope_ref:null, max_chars:50000, viewport_only:false, include_text:false, attributes:true},
          {op:"page_find", ...find, role:"generic", attributes:true}]) {
          // #14812: each read has a new random marker value, so one name stands for it in both rounds.
          const reply = await run(ASK, {...base, ...ask}), mark = reply.result?.text_marker;
          answers.push(mark ? JSON.parse(JSON.stringify(reply).replaceAll(mark, "MARK")) : reply);
          assert.equal(answers.at(-1).ok, true, JSON.stringify(answers.at(-1)));
        }
        if (off) assert.equal(await run(BUTTON, tab), null, "the marks are still drawn");
        else assert.equal((await button(run, tab, kind)).home, "hidden");
        rounds.push(answers);
      }
      assert.deepEqual(rounds[0], rounds[1], kind);
      assert.ok(rounds[0][4].result.elements.some(e => e.id === "full"), "no attributes were read");
      // An open root is read, so the comparison covers what is in the dialog; a closed one is not readable.
      assert.equal(rounds[0][2].result.matches.length, kind === "shadow" ? 0 : 1, kind);
      await run(HIDE, false);
    });
    each.end();
  }, {prelude:PRELUDE}));

test("an element slotted under the button in a shadow dialog is not covered and takes the agent's click", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    const {tab, document} = await worked(run, url), rounds = [];
    await run(PAGE, {tab, call:"cover", arg:"slotted"});
    const {x, y, home} = await button(run, tab, "slotted");
    assert.equal(home, "slots");
    for (const off of [false, true]) {
      await run(HIDE, off);
      if (off) assert.equal(await run(BUTTON, tab), null, "the marks are still drawn");
      await run(PLACE, {tab, id:"target", x, y});
      const found = await run(ASK, {op:"page_find", tab, document, role:"button", name:"Under Cancel", text:null, within_ref:null, limit:5});
      const [match] = found.result.matches;
      const click = await run(ASK, {op:"page_click", tab, document, ref:match.ref, dialog:"dismiss"});
      assert.equal(click.ok, true, `${off ? "without" : "under"} the marks: ${JSON.stringify(click)}`);
      rounds.push({match, path:click.result.path, seen:await run(SEEN, tab)});
      if (!off) await button(run, tab, "after the click");
    }
    await run(HIDE, false);
    assert.equal(rounds[0].match.covered, undefined);
    assert.equal(rounds[0].seen.clicks, "target,");
    assert.deepEqual(rounds[0], rounds[1]);
  }, {prelude:PRELUDE}));

test("a dialog the agent's own click opened is read, clicked and cancelled", {timeout:90000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run, url} = browser, {tab, document} = await worked(run, url);
    const found = await run(ASK, {op:"page_find", tab, document, role:"button", name:"Open the dialog", text:null, within_ref:null, limit:5});
    const click = await run(ASK, {op:"page_click", tab, document, ref:found.result.matches[0].ref, dialog:"dismiss"});
    assert.equal(click.ok, true, JSON.stringify(click));
    // The next op moves the marks itself, without waiting for a look.
    await read(run, tab);
    const at = await run(BUTTON, tab);
    assert.deepEqual([at.home, at.onTop], ["outer", true]);
    await openBar(t, run, {tab, document}, "a dialog the agent opened");
    await underButton({run, tab, document});
    await cancelled(t, browser, {ask:capture(tab, document), tab, url, what:"a dialog the agent opened"});
    await handBack(run, tab);
  }, {prelude:PRELUDE}));
