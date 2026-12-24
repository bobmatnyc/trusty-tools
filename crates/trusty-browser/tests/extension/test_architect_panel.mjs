// #13420: the Architect panel page and the worker behind it, in real Chromium with a temporary profile.
// Why: the fake DOM has no layout, so it cannot show whether a reply is on screen; the fake storage cannot show
//   that Chrome's own local storage area keeps a reply written beside a selection.
// What: seeds the stored threads, opens architect_panel.html at a side panel's size and hands the worker's panel
//   link `panel_reply` pushes, as the native port would. No native host is connected.
// Run: node --test crates/trusty-browser/tests/extension/test_architect_panel.mjs
// Test: `a new reply scrolls into view when the list is at the bottom`.
import assert from "node:assert/strict";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {sleep, withChromium} from "./lib/chromium.mjs";

// withChromium serves one page on loopback; this test does not visit it.
const UNUSED = fileURLToPath(new URL("fixtures/background_click.html", import.meta.url));
const SEED = `count => chrome.storage.local.set({architect_panel:{seen:[], threads:[1, 2].map(n => ({id:"t-" + n, title:"Thread " + n,
  created:n, messages:Array.from({length:n === 1 ? count : 1}, (_, i) => ({key:"m-" + n + "-" + i, role:"owner",
    text:"message " + i + " of the thread", state:"answered", task_id:"pn-T01@" + i, at:1}))}))}})`;
const PUSH = `m => { panel.push({op:"panel_reply", task_id:"pn-T01@1", text:m.reply_id, ...m}); }`;
const STORED = `async () => (await chrome.storage.local.get("architect_panel")).architect_panel`;
// The list's scroller, the last message's box and whether it is on screen.
const VIEW = `() => {
  const main = document.querySelector("main"), port = main.getBoundingClientRect();
  const last = document.getElementById("messages").lastElementChild, box = last?.getBoundingClientRect();
  return {top:main.scrollTop, end:main.scrollHeight - main.clientHeight, scrolls:main.scrollHeight > main.clientHeight,
    gap:main.scrollHeight - main.scrollTop - main.clientHeight, width:main.clientWidth, height:main.clientHeight,
    scrollbar:main.offsetWidth - main.clientWidth, lastHeight:box?.height, following,
    text:last?.lastElementChild.textContent, visibility:document.visibilityState,
    startShown:!!box && box.top >= port.top - 1 && box.top < port.bottom,
    endShown:!!box && box.bottom <= port.bottom + 1 && box.bottom > port.top,
    threads:[...document.querySelectorAll(".thread")].map(b => b.textContent),
    selected:document.querySelector(".thread.selected")?.textContent};
}`;
const FOLLOWS = 48; // NEAR_END_PX in architect_panel.js.
// Long enough for a pending scroll event and a size change to reach the page.
const FRAMES = `() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))`;
const SCROLL = `async top => { document.querySelector("main").scrollTop = top; await (${FRAMES})(); }`;
const CLICK = `title => [...document.querySelectorAll(".thread")].find(b => b.textContent.startsWith(title)).click()`;
async function until(page, what, ok) {
  let view;
  for (let i = 0; i < 60; i++) { view = await page.run(VIEW); if (ok(view)) return view; await sleep(50); }
  assert.fail(what + ": " + JSON.stringify(view));
}
// A failed view check prints what was measured: scrollbars, fonts and builds lay the list out differently.
const says = (what, view) => what + ": " + JSON.stringify({...view, text:view.text?.slice(0, 40)});
const sees = (view, what, end = true) => assert.equal(view.endShown, end, says(what, view));
const stays = (view, top, what) => assert.deepEqual([view.top, view.endShown], [top, false], says(what, view));
const shows = (page, text) => until(page, "never rendered " + text, v => v.text === text);

test("a new reply scrolls into view when the list is at the bottom", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(SEED, 20);
    const page = await openPage("architect_panel.html", 360, 700);
    const loaded = await shows(page, "message 19 of the thread");
    assert.deepEqual([loaded.visibility, loaded.scrolls], ["visible", true], says("the harness must scroll a visible page", loaded));
    await page.run(SCROLL, 100000);
    await run(PUSH, {thread:"t-1", reply_id:"at the bottom"});
    await shows(page, "at the bottom");
    sees(await page.run(VIEW), "a reply at the bottom");

    await page.run(SCROLL, (await page.run(VIEW)).end - 30);
    await run(PUSH, {thread:"t-1", reply_id:"near the bottom"});
    await shows(page, "near the bottom");
    sees(await page.run(VIEW), "a reply near the bottom");

    // A status poll that changes nothing does not move a reader near the end.
    const near = (await page.run(VIEW)).end - 30;
    await page.run(SCROLL, near);
    await page.run("() => poll()");
    const polled = await page.run(VIEW);
    assert.equal(polled.top, near, says("a status poll", polled));

    // A reader who scrolled up stays where they are, for a reply to this thread and to another.
    await page.run(SCROLL, 200);
    await run(PUSH, {thread:"t-1", reply_id:"while reading"});
    stays(await shows(page, "while reading"), 200, "a reply to a reader who scrolled up");
    await run(PUSH, {thread:"t-2", reply_id:"elsewhere"});
    await until(page, "the other thread was not marked", v => v.threads[1] === "Thread 2 · new reply");
    stays(await page.run(VIEW), 200, "a reply to another thread");

    // A reply taller than the list shows its start.
    await page.run(SCROLL, 100000);
    const tall = Array.from({length:80}, (_, i) => "line " + i).join("\n");
    await run(PUSH, {thread:"t-1", reply_id:"tall", text:tall});
    await shows(page, tall);
    const start = await page.run(VIEW);
    assert.ok(start.lastHeight > start.height, says("the reply is taller than the list", start));
    assert.equal(start.startShown, true, says("the start of a tall reply", start));
  }));

test("opening a thread shows its latest message and follows it", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(SEED, 20);
    const page = await openPage("architect_panel.html", 360, 700);
    await until(page, "opening did not show the latest message", v => v.endShown);
    // The status box and a shorter panel shrink the list with no scroll by the reader.
    await page.run(`() => { document.getElementById("text").rows = 12; }`);
    await sleep(300);
    await run(PUSH, {thread:"t-1", reply_id:"after a resize"});
    await shows(page, "after a resize");
    sees(await page.run(VIEW), "a reply after a resize");
    // A scroll position left in one thread does not carry over to the next.
    await page.run(SCROLL, 100);
    await page.run(CLICK, "Thread 2");
    await shows(page, "message 0 of the thread");
    await page.run(CLICK, "Thread 1");
    await shows(page, "after a resize");
    sees(await page.run(VIEW), "opening the thread again");
  }));

test("a reader who has not scrolled keeps following when the list changes size", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(SEED, 20);
    const page = await openPage("architect_panel.html", 360, 700);
    await until(page, "opening did not show the latest message", v => v.endShown);
    const replied = async reply_id => { await run(PUSH, {thread:"t-1", reply_id}); return shows(page, reply_id); };
    // Opening scrolls the list; it shrinks in the same task, so the scroll event finds it already smaller.
    await page.run(CLICK, "Thread 2");
    await page.run(FRAMES);
    const tall = (await page.run(VIEW)).height;
    await page.run(`async () => { (${CLICK})("Thread 1"); document.getElementById("text").rows = 12; await (${FRAMES})(); }`);
    const shrunk = await page.run(VIEW);
    assert.ok(tall - shrunk.height > FOLLOWS, says("the list shrank from " + tall, shrunk));
    sees(await replied("after a late scroll event"), "a late scroll event");
    // A narrower panel rewraps the messages, and Chromium moves the list to keep the text in place. Each width is
    //   tried with that turned on; the first that moves the list and leaves its end out of view is then set again
    //   under the panel's own setting.
    const tried = await page.run(`async follows => {
      const main = document.querySelector("main"), frames = ${FRAMES}, scroll = ${SCROLL};
      const atEnd = async () => { document.body.style.width = ""; await frames(); await scroll(100000); };
      document.getElementById("text").rows = 1;
      let width = document.body.clientWidth, moved = 0, gap = 0;
      while (width > 80 && !(moved > follows && gap > follows)) {
        await atEnd();
        const from = main.scrollTop;
        main.style.overflowAnchor = "auto";
        document.body.style.width = (width -= 20) + "px";
        await frames();
        moved = main.scrollTop - from;
        gap = main.scrollHeight - main.scrollTop - main.clientHeight;
      }
      await atEnd();
      document.body.style.width = width + "px";
      await frames();
      return {width, moved, gap};
    }`, FOLLOWS);
    assert.ok(tried.moved > FOLLOWS && tried.gap > FOLLOWS, says("Chromium moved the list, " + JSON.stringify(tried), await page.run(VIEW)));
    const narrow = await replied("after a narrower panel");
    assert.ok(narrow.lastHeight < narrow.height, says("the reply fits the list", narrow));
    sees(narrow, "a narrower panel");
    // The list grows, which clamps its position, and shrinks again before the scroll event of the clamp arrives.
    await page.run(`async () => {
      document.body.style.width = "";
      document.getElementById("text").rows = 12;
      await (${SCROLL})(100000);
    }`);
    const clamped = await page.run(`async () => {
      const main = document.querySelector("main"), from = main.scrollTop;
      const text = document.getElementById("text"), laidOut = () => new Promise(done => {
        const seen = new ResizeObserver(() => { seen.disconnect(); done(); });
        seen.observe(main);
      });
      text.hidden = true;
      await laidOut();
      const by = from - main.scrollTop;
      text.hidden = false;
      await (${FRAMES})();
      return by;
    }`);
    assert.ok(clamped > FOLLOWS, says("the list was clamped by " + clamped, await page.run(VIEW)));
    sees(await replied("after a clamp"), "grown, then shrunk");
    // The same changes do not make a reader who scrolled up follow.
    await page.run(SCROLL, 200);
    await page.run(`async () => { document.getElementById("text").rows = 3; await (${FRAMES})(); }`);
    stays(await replied("while reading"), 200, "a reader who scrolled up");
  }));

test("a scroll up beside a new reply is the reader's", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(SEED, 20);
    const page = await openPage("architect_panel.html", 360, 700);
    await until(page, "opening did not show the latest message", v => v.endShown);
    // The reply is rendered in the same task as the scroll, so no scroll event separates them.
    const beside = order => page.run(`async before => {
      const main = document.querySelector("main");
      const reply = () => { data.threads[0].messages.push({key:"k" + before, role:"architect", text:"beside", task_id:"pn-T01@1"}); render(); };
      if (before) { main.scrollTop = 200; reply(); } else { reply(); main.scrollTop = 200; }
      await (${FRAMES})();
    }`, order);
    for (const before of [true, false]) {
      await page.run(SCROLL, 100000);
      await beside(before);
      await run(PUSH, {thread:"t-1", reply_id:"next " + before});
      const view = await shows(page, "next " + before);
      stays(view, 200, before ? "scrolled, then a reply" : "a reply, then scrolled");
    }
  }));

const ZOOM = `async factor => { await chrome.tabs.setZoom((await chrome.tabs.getCurrent()).id, factor); }`;
test("a zoom is not the reader's scroll, and a slow scroll is", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(SEED, 20);
    const page = await openPage("architect_panel.html", 360, 700);
    await until(page, "opening did not show the latest message", v => v.endShown);
    const replied = async reply_id => { await run(PUSH, {thread:"t-1", reply_id}); return shows(page, reply_id); };
    const zoom = async factor => {
      const ratio = await page.run("() => devicePixelRatio");
      await page.run(ZOOM, factor);
      for (let i = 0; i < 60 && await page.run("() => devicePixelRatio") === ratio; i++) await sleep(50);
      await page.run(FRAMES);
      return page.run(VIEW);
    };
    // A position that is a multiple of 10 is whole at 110% too; a list 1 px shorter moves its end off it.
    if ((await page.run(VIEW)).top % 10 === 0) await page.run(`() => { document.getElementById("text").style.marginTop = "1px"; }`);
    await page.run(SCROLL, 100000);
    const before = await page.run(VIEW), zoomed = await zoom(1.1);
    assert.ok(zoomed.top !== before.top && Math.abs(zoomed.top - before.top) < 1, says("the zoom rounded the position " + before.top, zoomed));
    assert.ok(zoomed.gap > FOLLOWS, says("the zoom left the end out of view", zoomed));
    sees(await replied("after zooming in"), "zoomed in");
    await zoom(0.9);
    sees(await replied("after zooming out"), "zoomed out");
    // At 110% one device pixel is under 1 CSS px. Every step is its own scroll event.
    await zoom(1.1);
    await page.run(SCROLL, 100000);
    const steps = await page.run(`async () => {
      const main = document.querySelector("main"), sizes = [];
      for (let i = 0; i < 90; i++) {
        const from = main.scrollTop;
        main.scrollTop = from - 1 / devicePixelRatio;
        sizes.push(from - main.scrollTop);
        await new Promise(r => requestAnimationFrame(r));
      }
      await (${FRAMES})();
      return sizes;
    }`);
    assert.ok(steps.every(s => s > 0 && s < 1), "every step is under 1 px: " + Math.max(...steps));
    const { top } = await page.run(VIEW);
    stays(await replied("after a slow scroll"), top, "a slow scroll up");
    // The rounding of a zoom does not make a reader who scrolled up follow.
    const held = await zoom(1);
    sees(held, "zoomed while reading", false);
    stays(await replied("while reading"), held.top, "a reply after the zoom");
  }));

test("a refresh that changes the height of the list keeps the reader's place", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(`() => chrome.storage.local.set({architect_panel:{seen:[], threads:[{id:"t-1", title:"Thread 1", created:1,
      messages:Array.from({length:20}, (_, i) => ({key:"m-" + i, role:"owner", text:"message " + i, state:"sent", task_id:"pn-T01@0101", at:0}))}]}})`);
    const page = await openPage("architect_panel.html", 360, 700);
    // The page's clock and its periodic refresh are the test's.
    await page.onLoad(`window.clock = 59 * 60000; Date.now = () => window.clock; window.ticks = []; window.setInterval = fn => window.ticks.push(fn);`);
    await page.reload();
    await until(page, "opening did not show the latest message", v => v.endShown);
    // The first width at which the longer wait takes more lines than the shorter one.
    const heights = await page.run(`async follows => {
      const list = document.getElementById("messages");
      const at = minutes => { window.clock = minutes * 60000; renderWaits(); return list.offsetHeight; };
      let width = document.body.clientWidth, pair;
      do { document.body.style.width = width + "px"; pair = [at(59), at(7 * 60 + 59)]; width -= 4; }
      while (width > 100 && pair[1] - pair[0] <= 2 * follows);
      at(59);
      await (${SCROLL})(100000);
      return pair;
    }`, FOLLOWS);
    assert.ok(heights[1] - heights[0] > 2 * FOLLOWS, says("the waits wrap differently, " + heights, await page.run(VIEW)));
    const refreshAt = async minutes => {
      const height = `() => document.getElementById("messages").offsetHeight`, before = await page.run(height);
      await page.run(`async minutes => { window.clock = minutes * 60000; for (const fn of window.ticks) fn(); await (${FRAMES})(); }`, minutes);
      const after = await page.run(height), view = await page.run(VIEW);
      assert.ok(Math.abs(after - before) > FOLLOWS, says("the refresh changed the height, " + before + " to " + after, view));
      return view;
    };
    sees(await refreshAt(7 * 60 + 59), "the list grew");
    await run(PUSH, {thread:"t-1", reply_id:"after a refresh", task_id:"pn-T02@0101"});
    sees(await shows(page, "after a refresh"), "a reply after the list grew");
    sees(await refreshAt(59), "the list shrank");
    // At the end of a reply taller than the list.
    const tall = Array.from({length:80}, (_, i) => "line " + i).join("\n");
    await run(PUSH, {thread:"t-1", reply_id:"tall", text:tall, task_id:"pn-T02@0101"});
    await shows(page, tall);
    await page.run(SCROLL, 100000);
    sees(await refreshAt(7 * 60 + 59), "the end of a tall reply");
    // The text at the top of the view of a reader who scrolled up stays there; the waits above it change height.
    const line = "() => document.querySelectorAll('.body')[8].getBoundingClientRect().top - document.querySelector('main').getBoundingClientRect().top";
    await page.run(SCROLL, (await page.run(VIEW)).top + await page.run(line) + 4);
    const before = await page.run(line);
    assert.ok(before < 0 && before > -8, "message 8 is at the top of the view: " + before);
    const reading = await refreshAt(59);
    const after = await page.run(line);
    assert.ok(Math.abs(after - before) <= 1, says("the reader's line moved from " + before + " to " + after, reading));
    sees(reading, "a refresh while reading", false);
  }));

test("selection and unread marks survive a real reload beside concurrent replies", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(SEED, 3);
    const page = await openPage("architect_panel.html", 360, 700);
    await until(page, "never loaded", v => v.selected === "Thread 1");
    const ids = Array.from({length:10}, (_, i) => "reply " + i);
    for (const [i, reply_id] of ids.entries()) {
      await Promise.all([run(PUSH, {thread:"t-1", reply_id}), page.run(CLICK, i % 2 ? "Thread 1" : "Thread 2")]);
    }
    await page.run(CLICK, "Thread 2");
    await until(page, "Thread 2 did not open", v => v.selected === "Thread 2");
    await run(PUSH, {thread:"t-1", reply_id:"last"});
    // The pushes queue behind the selection writes; the last one stored means every one before it is done.
    let stored;
    for (let i = 0; i < 100 && !(stored = await run(STORED)).seen.includes("last"); i++) await sleep(50);
    assert.deepEqual(stored.seen, [...ids, "last"], "every reply is stored");
    assert.deepEqual(stored.threads[0].messages.map(m => m.reply_id).filter(Boolean), [...ids, "last"]);
    await until(page, "Thread 1 was not marked", v => v.threads[0] === "Thread 1 · new reply");
    await page.reload();
    const after = await until(page, "the selection was lost", v => v.selected === "Thread 2");
    assert.deepEqual(after.threads, ["Thread 1 · new reply", "Thread 2"]);
    await page.run(CLICK, "Thread 1");
    const read = await until(page, "the mark did not clear", v => v.threads[0] === "Thread 1");
    assert.deepEqual([read.text, read.endShown], ["last", true], says("opening the unread thread", read));
  }));
