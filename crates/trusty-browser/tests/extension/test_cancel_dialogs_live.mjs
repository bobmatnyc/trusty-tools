// #12983: the marks inside a page's own dialog, in real Chromium: what the dialog's field and handlers notice, what a
// read reports, and that a press on Cancel arrives.
// Why: the marks become a child of the dialog and a press goes through it, which a stand-in page cannot judge.
// Run: node --test --test-concurrency=1 crates/trusty-browser/tests/extension/test_cancel_dialogs_live.mjs
// Test: `a half-typed field keeps its focus, value and selection when the marks move into its dialog`,
//   `a press works in a dialog that closes on ...` (one test per way to close),
//   `reads in a dialog inside a shadow root are the same with and without the marks`,
//   `a dialog the agent's own click opened is read, clicked and cancelled`.
import assert from "node:assert/strict";
import test from "node:test";
import {FIXTURE, PAGE, PRELUDE, button, cancelled, capture, handBack, read, worked} from "./lib/cancel_live.mjs";
import {ASK, BUTTON, HIDE, underButton} from "./lib/cancel_under.mjs";
import {sleep, withChromium} from "./lib/chromium.mjs";

const HALF = {open:true, focused:true, value:"half typed", selection:[2, 6], seen:[]};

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

// The press lands outside the dialog's box, since the banner is at the page's edge.
for (const [closes, how] of [["any", "the browser's light dismiss"], ["click", "a click outside it"],
  ["mousedown", "a mousedown outside it"], ["pointerdown", "a pointerdown outside it"]]) {
  test(`a press works in a dialog that closes on ${how}`, {timeout:60000}, t =>
    withChromium(t, FIXTURE, async browser => {
      const {run, url} = browser, {tab, document} = await worked(run, url);
      await cancelled(t, browser, {ask:capture(tab, document), tab, url, what:how,
        before:() => run(PAGE, {tab, call:"draft", arg:closes})});
      const {open, seen} = await run(PAGE, {tab, call:"draftState"});
      t.diagnostic(`${how}: the dialog is ${open ? "still open" : "closed"}, it saw ${JSON.stringify(seen)}`);
      await handBack(run, tab);
    }, {prelude:PRELUDE}));
}

test("reads in a dialog inside a shadow root are the same with and without the marks", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async ({run, url}) => {
    for (const kind of ["shadow", "open shadow"]) {
      const {tab, document} = await worked(run, `${url}?${encodeURIComponent(kind)}`);
      await run(PAGE, {tab, call:"cover", arg:kind});
      const rounds = [];
      for (const off of [false, true]) {
        await run(HIDE, off);
        const base = {tab, document}, find = {role:null, name:null, text:null, within_ref:null, limit:10};
        const answers = [];
        for (const ask of [{op:"page_read", scope_ref:null, max_chars:50000, viewport_only:false, include_text:true},
          {op:"page_find", ...find, role:"button"}, {op:"page_find", ...find, name:"Under Cancel"}, {op:"page_find", ...find, role:"dialog"}]) {
          answers.push(await run(ASK, {...base, ...ask}));
          assert.equal(answers.at(-1).ok, true, JSON.stringify(answers.at(-1)));
        }
        if (off) assert.equal(await run(BUTTON, tab), null, "the marks are still drawn");
        else assert.equal((await button(run, tab, kind)).home, "hidden");
        rounds.push(answers);
      }
      assert.deepEqual(rounds[0], rounds[1], kind);
      // An open root is read, so the comparison covers what is in the dialog; a closed one is not readable.
      assert.equal(rounds[0][2].result.matches.length, kind === "shadow" ? 0 : 1, kind);
      await run(HIDE, false);
    }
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
    await underButton({run, tab, document});
    await cancelled(t, browser, {ask:capture(tab, document), tab, url, what:"a dialog the agent opened"});
    await handBack(run, tab);
  }, {prelude:PRELUDE}));
