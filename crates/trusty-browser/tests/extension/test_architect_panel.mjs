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
    text:last?.lastElementChild.textContent, visibility:document.visibilityState,
    startShown:!!box && box.top >= port.top - 1 && box.top < port.bottom,
    endShown:!!box && box.bottom <= port.bottom + 1 && box.bottom > port.top,
    threads:[...document.querySelectorAll(".thread")].map(b => b.textContent),
    selected:document.querySelector(".thread.selected")?.textContent};
}`;
// Long enough for a pending scroll event and a size change to reach the page.
const FRAMES = `() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))`;
const SCROLL = `async top => { document.querySelector("main").scrollTop = top; await (${FRAMES})(); }`;
const CLICK = `title => [...document.querySelectorAll(".thread")].find(b => b.textContent.startsWith(title)).click()`;
async function until(page, what, ok) {
  let view;
  for (let i = 0; i < 60; i++) { view = await page.run(VIEW); if (ok(view)) return view; await sleep(50); }
  assert.fail(what + ": " + JSON.stringify(view));
}
const shows = (page, text) => until(page, "never rendered " + text, v => v.text === text);

test("a new reply scrolls into view when the list is at the bottom", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(SEED, 20);
    const page = await openPage("architect_panel.html", 360, 700);
    const loaded = await shows(page, "message 19 of the thread");
    assert.deepEqual([loaded.visibility, loaded.scrolls], ["visible", true], "the harness must scroll a visible page");
    await page.run(SCROLL, 100000);
    await run(PUSH, {thread:"t-1", reply_id:"at the bottom"});
    await shows(page, "at the bottom");
    assert.equal((await page.run(VIEW)).endShown, true, "a reply at the bottom");

    await page.run(SCROLL, (await page.run(VIEW)).end - 30);
    await run(PUSH, {thread:"t-1", reply_id:"near the bottom"});
    await shows(page, "near the bottom");
    assert.equal((await page.run(VIEW)).endShown, true, "a reply near the bottom");

    // A status poll that changes nothing does not move a reader near the end.
    const near = (await page.run(VIEW)).end - 30;
    await page.run(SCROLL, near);
    await page.run("() => poll()");
    assert.equal((await page.run(VIEW)).top, near);

    // A reader who scrolled up stays where they are, for a reply to this thread and to another.
    await page.run(SCROLL, 200);
    await run(PUSH, {thread:"t-1", reply_id:"while reading"});
    const reading = await shows(page, "while reading");
    assert.deepEqual([reading.top, reading.endShown], [200, false]);
    await run(PUSH, {thread:"t-2", reply_id:"elsewhere"});
    await until(page, "the other thread was not marked", v => v.threads[1] === "Thread 2 · new reply");
    assert.equal((await page.run(VIEW)).top, 200);

    // A reply taller than the list shows its start.
    await page.run(SCROLL, 100000);
    const tall = Array.from({length:80}, (_, i) => "line " + i).join("\n");
    await run(PUSH, {thread:"t-1", reply_id:"tall", text:tall});
    await shows(page, tall);
    assert.equal((await page.run(VIEW)).startShown, true, "the start of a tall reply");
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
    assert.equal((await page.run(VIEW)).endShown, true);
    // A scroll position left in one thread does not carry over to the next.
    await page.run(SCROLL, 100);
    await page.run(CLICK, "Thread 2");
    await shows(page, "message 0 of the thread");
    await page.run(CLICK, "Thread 1");
    await shows(page, "after a resize");
    assert.equal((await page.run(VIEW)).endShown, true);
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
    await page.run(`async () => { (${CLICK})("Thread 1"); document.getElementById("text").rows = 12; await (${FRAMES})(); }`);
    assert.equal((await replied("after a late scroll event")).endShown, true, "a late scroll event");
    // A narrower panel rewraps the messages, and Chromium moves the list to keep the text in place.
    await page.run(`async () => { document.body.style.width = "120px"; await (${FRAMES})(); }`);
    assert.equal((await replied("after a narrower panel")).endShown, true, "a narrower panel");
    // The list grows, which clamps its position, and shrinks again before the scroll event of the clamp arrives.
    await page.run(`async () => {
      const text = document.getElementById("text"), laidOut = () => new Promise(done => {
        const seen = new ResizeObserver(() => { seen.disconnect(); done(); });
        seen.observe(document.querySelector("main"));
      });
      text.hidden = true;
      await laidOut();
      text.hidden = false;
      await (${FRAMES})();
    }`);
    assert.equal((await replied("after a clamp")).endShown, true, "grown, then shrunk");
    // The same changes do not make a reader who scrolled up follow.
    await page.run(SCROLL, 200);
    await page.run(`async () => { document.getElementById("text").rows = 3; await (${FRAMES})(); }`);
    const reading = await replied("while reading");
    assert.deepEqual([reading.top, reading.endShown], [200, false]);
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
      assert.deepEqual([view.top, view.endShown], [200, false], before ? "scrolled, then a reply" : "a reply, then scrolled");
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
    const before = await page.run(VIEW), zoomed = await zoom(1.1);
    assert.ok(zoomed.top !== before.top && Math.abs(zoomed.top - before.top) < 1, "the zoom rounded the position: " + zoomed.top);
    assert.equal((await replied("after zooming in")).endShown, true, "zoomed in");
    await zoom(0.9);
    assert.equal((await replied("after zooming out")).endShown, true, "zoomed out");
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
    const reading = await replied("after a slow scroll");
    assert.deepEqual([reading.top, reading.endShown], [top, false], "a slow scroll up");
    // The rounding of a zoom does not make a reader who scrolled up follow.
    const held = await zoom(1);
    assert.deepEqual([(await replied("while reading")).top, held.endShown], [held.top, false], "zoomed while reading");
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
    const refreshAt = async minutes => {
      const height = `() => document.getElementById("messages").offsetHeight`, before = await page.run(height);
      await page.run(`async minutes => { window.clock = minutes * 60000; for (const fn of window.ticks) fn(); await (${FRAMES})(); }`, minutes);
      assert.ok(Math.abs(await page.run(height) - before) > 48, "the refresh changed the height");
      return page.run(VIEW);
    };
    assert.equal((await refreshAt(7 * 60 + 59)).endShown, true, "the list grew");
    await run(PUSH, {thread:"t-1", reply_id:"after a refresh", task_id:"pn-T02@0101"});
    assert.equal((await shows(page, "after a refresh")).endShown, true, "a reply after the list grew");
    assert.equal((await refreshAt(59)).endShown, true, "the list shrank");
    // At the end of a reply taller than the list.
    const tall = Array.from({length:80}, (_, i) => "line " + i).join("\n");
    await run(PUSH, {thread:"t-1", reply_id:"tall", text:tall, task_id:"pn-T02@0101"});
    await shows(page, tall);
    await page.run(SCROLL, 100000);
    assert.equal((await refreshAt(7 * 60 + 59)).endShown, true, "the end of a tall reply");
    // The text at the top of the view of a reader who scrolled up stays there; the waits above it change height.
    const line = "() => document.querySelectorAll('.body')[8].getBoundingClientRect().top - document.querySelector('main').getBoundingClientRect().top";
    await page.run(SCROLL, (await page.run(VIEW)).top + await page.run(line) + 4);
    const before = await page.run(line);
    assert.ok(before < 0 && before > -8, "message 8 is at the top of the view: " + before);
    const reading = await refreshAt(59);
    const after = await page.run(line);
    assert.ok(Math.abs(after - before) <= 1, "the reader's line moved from " + before + " to " + after);
    assert.equal(reading.endShown, false);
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
    assert.deepEqual([read.text, read.endShown], ["last", true]);
  }));
