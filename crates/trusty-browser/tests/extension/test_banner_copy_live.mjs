// #12983: a page copies the banner with HTML in canvas (drawElementImage), in real Chromium with the shipped extension.
// Why: Chrome lets a page move our host into a canvas of its own and draw it there, closed root and all, so the page
//   could read the names off the pixels. Only a real Chromium shows that a sealed canvas is left out of the copy.
// What: the page takes the marks, or its own element they are in, and copies them while three tabs say different things.
//   The copies must be the same picture. Two controls must succeed, else the test proves nothing: a canvas in a closed
//   root that is built like the banner's but not sealed is copied with its text, and the banner's own colour arrives.
// Run: node --test --test-concurrency=1 crates/trusty-browser/tests/extension/test_banner_copy_live.mjs
// Test: `a page that copies the marks into its own canvas gets no name`,
//   `a page that keeps the marks in its canvas gets no name while they are drawn again`.
import assert from "node:assert/strict";
import test from "node:test";
import {FIXTURE, PAGE, PRELUDE, button, cases, line, worked} from "./lib/cancel_live.mjs";
import {ASK} from "./lib/cancel_under.mjs";
import {sleep, withChromium} from "./lib/chromium.mjs";

const NAMES = [["zebraclient", "quartzfolder"], ["mm", "wwwwwwwwwwwwwwwwwwww"], [null, null]];
const mark = async (run, tab, [client, project]) => {
  const reply = await run(ASK, {op:"tab_mark", tab, client, project, on:true});
  assert.equal(reply.ok, true, JSON.stringify(reply));
};
// Both controls of one copy; every copy needs them, the one without names too.
function proves(copy) {
  assert.equal(copy.api, true, "this Chromium has no drawElementImage: nothing is proven");
  assert.equal(copy.control.error ?? copy.marks.error, undefined, JSON.stringify(copy));
  assert.ok(copy.control.line > 10, `the control's text was not copied: ${JSON.stringify(copy)}`);
  assert.ok(copy.marks.brown > 1000, `the banner was not copied: ${JSON.stringify(copy)}`);
}
// Each copy is compared whole: `hash` is over every pixel, so a name that arrives anywhere, in any colour, makes the
//   copies differ. A count of white pixels where the line should be proves less: the white button counts as well.
// `copies`: one for each of NAMES, short, long and none.
function samePicture(copies) {
  assert.equal(copies.length, NAMES.length);
  copies.forEach(proves);
  assert.equal(new Set(copies.map(c => c.control.hash)).size, NAMES.length, "the control's texts look the same");
  assert.equal(new Set(copies.map(c => c.marks.hash)).size, 1, "the copy depends on the names");
}
// The same for one page that copies at each frame while the names change; `seen` holds each different answer once.
function oneStandingPicture(copy) {
  proves(copy);
  assert.ok(copy.rounds > 10, `only ${copy.rounds} copies`);
  assert.equal(copy.seen.length, 1, "the copy depends on the names while they change");
  assert.ok(JSON.parse(copy.seen[0]).brown > 1000, "no copy holds the banner");
}

// What the page opens over the banner before it copies, and the id of its element the marks are then in.
const PLACES = {"the bare page":[null, null], "its own dialog":["dialog", "outer"], "its full-screen element":["full screen", "stage"]};
test("a page that copies the marks into its own canvas gets no name", {timeout:150000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run, press} = browser, each = cases(t);
    for (const [what, [kind, within]] of Object.entries(PLACES)) await each.run(what, async () => {
      const copies = [], shots = [];
      for (const [i, names] of NAMES.entries()) {
        const url = `${browser.url}?${encodeURIComponent(what)}${i}`, {tab} = await worked(run, url);
        if (kind === "full screen") await press(url, {x:30, y:305});
        else if (kind) await run(PAGE, {tab, call:"cover", arg:kind});
        await mark(run, tab, names);
        await sleep(600);
        const {home} = await button(run, tab, what);
        assert.equal(home, within ?? "html");
        shots.push((await line(browser, tab, url)).png);
        const copy = await run(PAGE, {tab, call:"copy", arg:{within, text:names.filter(Boolean).join(" ") || "An agent"}});
        t.diagnostic(`${what}, ${names}: ${JSON.stringify(copy)}`);
        copies.push(copy);
      }
      assert.equal(new Set(shots).size, NAMES.length, "the user does not see the names");
      samePicture(copies);
    });
    each.end();
  }, {prelude:PRELUDE}));

test("a page that keeps the marks in its canvas gets no name while they are drawn again", {timeout:60000}, t =>
  withChromium(t, FIXTURE, async browser => {
    const {run, url} = browser, {tab} = await worked(run, url);
    await button(run, tab, "the bare page");
    const work = run(PAGE, {tab, call:"copy", arg:{within:null, text:"control", standing:3000}});
    work.catch(() => {});
    // The names arrive, change and arrive again while the page copies at each frame.
    for (let i = 0; i < 8; i++) { await sleep(300); await mark(run, tab, NAMES[i % 3]); }
    const copy = await work;
    t.diagnostic(`standing: ${JSON.stringify(copy)}`);
    oneStandingPicture(copy);
  }, {prelude:PRELUDE}));
