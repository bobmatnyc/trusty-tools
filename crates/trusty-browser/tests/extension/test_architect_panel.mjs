// #13300, #13420: the Architect panel page and the worker behind it, in real Chromium with a temporary profile.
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

// #13300: the redesigned page: history, states, composer and width.
const KEYS = {Escape:27, Enter:13, Tab:9, ArrowDown:40, ArrowUp:38, Home:36, End:35};
async function press(page, key, modifiers = 0) {
  const event = {key, code:key, modifiers, windowsVirtualKeyCode:KEYS[key], ...(key === "Enter" ? {text:"\r"} : {})};
  await page.cdp("Input.dispatchKeyEvent", {type:"keyDown", ...event});
  await page.cdp("Input.dispatchKeyEvent", {type:"keyUp", ...event});
}
// The page with its status poll replaced: no native host is connected here, so every real poll says `disconnected`.
async function stateOf(page, state) {
  await page.run(`() => { poll = async () => {}; }`);
  await sleep(200); // A poll already on its way ends first.
  await page.run(`name => { state = name; renderStatus(); }`, state);
}
async function onlinePanel(run, openPage, width = 375) {
  await run(SEED, 20);
  const page = await openPage("architect_panel.html", width, 700);
  await page.cdp("Emulation.setFocusEmulationEnabled", {enabled:true});
  await until(page, "never loaded", v => v.selected === "Thread 1");
  await stateOf(page, "online");
  return page;
}
// What the owner can see and where the focus is. `seen` needs a box in the window with nothing over its centre.
const CHROME = `() => {
  const seen = id => {
    const el = document.getElementById(id), box = el?.getBoundingClientRect();
    if (!box?.width || !box.height) return false;
    const top = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
    return !!top && (el.contains(top) || top.contains(el) && top !== document.body && top !== document.documentElement);
  };
  const at = document.activeElement, toggle = document.getElementById("history-toggle");
  return {history:seen("history"), expanded:toggle?.getAttribute("aria-expanded"), name:toggle?.getAttribute("aria-label"),
    badge:seen("unread-badge") && document.getElementById("unread-badge").textContent,
    focus:at?.classList.contains("thread") ? at.textContent : at?.id,
    current:[...document.querySelectorAll('.thread[aria-current="true"]')].map(b => b.textContent)};
}`;

test("the history opens, closes and returns focus by keyboard", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    const page = await onlinePanel(run, openPage);
    const look = () => page.run(CHROME);
    assert.deepEqual([(await look()).history, (await look()).expanded], [false, "false"], "closed at first");
    await page.run(`() => document.getElementById("history-toggle").focus()`);
    await press(page, "Enter");
    let now = await look();
    assert.deepEqual([now.history, now.expanded, now.focus, now.current], [true, "true", "Thread 1", ["Thread 1"]]);
    // The chat under it is out of reach: Tab never lands in the list or the composer.
    const visited = [];
    for (let i = 0; i < 8; i++) { await press(page, "Tab"); visited.push((await look()).focus); }
    assert.ok(!visited.some(id => ["text", "send", "scroller"].includes(id)), visited.join());
    assert.ok(visited.includes("Thread 2"), visited.join());
    await press(page, "Escape");
    now = await look();
    assert.deepEqual([now.history, now.expanded, now.focus], [false, "false", "history-toggle"], "Escape");
    // The button closes it too, and keeps the focus.
    await press(page, "Enter");
    await page.run(`() => { const b = document.getElementById("history-toggle"); b.focus(); b.click(); }`);
    now = await look();
    assert.deepEqual([now.history, now.focus], [false, "history-toggle"], "the button");
    // Arrow keys move, Enter chooses, and the focus goes to the composer of the chosen thread.
    await press(page, "Enter");
    await press(page, "ArrowDown");
    assert.equal((await look()).focus, "Thread 2");
    await press(page, "ArrowDown");
    assert.equal((await look()).focus, "Thread 2", "the last row holds");
    await press(page, "Home");
    assert.equal((await look()).focus, "Thread 1");
    await press(page, "End");
    await press(page, "Enter");
    now = await look();
    assert.deepEqual([now.history, now.focus, now.current], [false, "text", ["Thread 2"]]);
    assert.equal((await page.run(VIEW)).text, "message 0 of the thread");
    // With the composer off, the focus goes to the history button instead of nowhere.
    await stateOf(page, "disconnected");
    await page.run(`() => document.getElementById("history-toggle").click()`);
    await press(page, "Enter");
    assert.equal((await look()).focus, "history-toggle");
  }));

test("an unread reply in another thread shows while the history is closed", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    const page = await onlinePanel(run, openPage);
    assert.deepEqual([(await page.run(CHROME)).badge, (await page.run(CHROME)).name], [false, "Chat history"]);
    await run(PUSH, {thread:"t-2", reply_id:"elsewhere"});
    await until(page, "the other thread was not marked", v => v.threads[1] === "Thread 2 · new reply");
    const now = await page.run(CHROME);
    assert.deepEqual([now.history, now.badge, now.name], [false, "1", "Chat history, 1 with a new reply"]);
    await page.run(CLICK, "Thread 2");
    await until(page, "the mark did not clear", v => v.threads[1] === "Thread 2");
    assert.equal((await page.run(CHROME)).badge, false);
  }));

test("a reply under the open history stays unread", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    const page = await onlinePanel(run, openPage);
    await page.run(`() => document.getElementById("history-toggle").click()`);
    await press(page, "End");
    await run(PUSH, {thread:"t-1", reply_id:"covered"});
    await until(page, "the covered reply was not marked", v => v.threads[0] === "Thread 1 · new reply");
    assert.equal((await page.run(CHROME)).focus, "Thread 2", "a rebuilt history keeps the focus");
    assert.equal((await run(STORED)).threads[0].unread, "covered");
    await press(page, "Escape");
    sees(await until(page, "the mark did not clear", v => v.threads[0] === "Thread 1"), "the reply once uncovered");
  }));

// Whether the status text is on screen, and what the dot tells assistive technology.
const STATUS = `() => {
  const box = document.getElementById("status"), {width, height, left, top} = box.getBoundingClientRect();
  const lines = [...box.children].map(c => c.textContent), dot = document.getElementById("connection");
  return {lines, shown:width > 100 && height > 20 && box.contains(document.elementFromPoint(left + width / 2, top + height / 2)),
    dot:dot?.getAttribute("aria-label"), expanded:dot?.getAttribute("aria-expanded")};
}`;
test("every offline state shows its explanation without a click", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    const page = await onlinePanel(run, openPage);
    for (const state of ["disconnected", "unconfigured", "architect_down", "architect_unknown"]) {
      await stateOf(page, state);
      const now = await page.run(STATUS), [label, detail] = await page.run("s => [STATES[s].label, STATES[s].detail]", state);
      assert.deepEqual(now, {lines:[label, detail], shown:true, dot:"Connection: " + label, expanded:"true"}, state);
      // A list that got shorter still shows its end to a reader who was there.
      sees(await page.run(VIEW), state);
    }
  }));

test("the online detail opens from the dot", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    const page = await onlinePanel(run, openPage);
    const closed = await page.run(STATUS);
    assert.deepEqual([closed.shown, closed.lines[0], closed.dot, closed.expanded], [false, "Architect online", "Connection: Architect online", "false"]);
    // Closed, a screen reader still finds the text.
    const {nodes} = await page.cdp("Accessibility.getFullAXTree");
    assert.ok(nodes.some(n => !n.ignored && n.name?.value === closed.lines[1]), "the detail is in the accessibility tree");
    await page.run(`() => document.getElementById("connection").focus()`);
    await press(page, "Enter");
    assert.deepEqual([(await page.run(STATUS)).shown, (await page.run(STATUS)).expanded], [true, "true"]);
    await press(page, "Enter");
    assert.equal((await page.run(STATUS)).shown, false);
  }));

test("nothing overflows sideways at 320 and 375 px and each button has a name", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    const long = "w".repeat(300), code = "<b onclick=x()>" + long + "</b>";
    await run(`text => chrome.storage.local.set({architect_panel:{seen:[], threads:[
      {id:"t-1", title:text, created:1, messages:[{key:"a", role:"owner", text, state:"failed", error:"Timeout", at:1},
        {key:"b", role:"owner", text, state:"sent", task_id:text, at:1}, {key:"c", role:"architect", text, task_id:text, at:1}]},
      {id:"t-2", title:"Thread 2", created:2, unread:"r", messages:[]}]}})`, code);
    for (const width of [320, 375, 1000]) {
      const page = await openPage("architect_panel.html", width, 700);
      await until(page, "never loaded", v => v.text !== undefined);
      await stateOf(page, "disconnected");
      await page.run(`text => { document.getElementById("notice").textContent = text; }`, long);
      for (const history of [false, true]) {
        if (history) await page.run(`() => document.getElementById("history-toggle").click()`);
        const wide = await page.run(`() => [document.documentElement, ...document.querySelectorAll("body, body *")]
          .filter(e => getComputedStyle(e).clipPath === "none" && !e.closest("svg"))
          .filter(e => e.scrollWidth > e.clientWidth + 1 && e.clientWidth || e.getBoundingClientRect().right > innerWidth + 1)
          .map(e => e.tagName + "#" + e.id + "." + e.className)`);
        assert.deepEqual(wide, [], width + " px, history " + history);
      }
      const names = await page.run(`() => [...document.querySelectorAll("button")].map(b => b.ariaLabel || b.textContent)`);
      assert.ok(names.every(Boolean), JSON.stringify(names));
      assert.equal(await page.run(`() => document.querySelectorAll("b, img").length`), 0, "the message built no element");
      assert.equal((await page.run(VIEW)).text, code);
    }
  }));

test("icons, dots and text meet the WCAG AA contrast in both schemes", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    const page = await onlinePanel(run, openPage);
    for (const value of ["light", "dark"]) {
      await page.cdp("Emulation.setEmulatedMedia", {features:[{name:"prefers-color-scheme", value}]});
      const ratios = await page.run(`() => {
        const css = getComputedStyle(document.documentElement);
        const light = name => {
          const [r, g, b] = css.getPropertyValue(name).trim().match(/[0-9a-f]{2}/gi).map(h => parseInt(h, 16) / 255)
            .map(c => c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
          return 0.2126 * r + 0.7152 * g + 0.0722 * b;
        };
        const ratio = (a, b) => { const [x, y] = [light(a), light(b)].sort((m, n) => n - m); return (x + 0.05) / (y + 0.05); };
        const text = [["--text", "--canvas"], ["--text", "--soft"], ["--muted", "--canvas"], ["--muted", "--soft"], ["--muted", "--surface"],
          ["--error", "--canvas"], ["--accent", "--canvas"], ["--accent", "--soft"], ["--on-accent", "--accent"],
          ["--text", "--card"], ["--muted", "--card"], ["--text", "--surface"]];
        const marks = ["--online", "--off", "--unset", "--down", "--unknown", "--accent"].map(name => [name, "--canvas"]);
        return [...text.map(p => [p.join(), ratio(...p), 4.5]), ...marks.map(p => [p.join(), ratio(...p), 3])];
      }`);
      for (const [pair, got, need] of ratios) assert.ok(got >= need, value + " " + pair + " is " + got.toFixed(2) + ", needs " + need);
    }
    const dots = new Set();
    for (const state of ["online", "disconnected", "unconfigured", "architect_down", "architect_unknown"]) {
      await stateOf(page, state);
      dots.add(await page.run(`() => getComputedStyle(document.getElementById("connection"), "::before").borderTopColor`));
    }
    assert.equal(dots.size, 5, "each state has its own dot colour");
    // The focus ring is drawn on every header button.
    await page.run(`() => document.getElementById("text").focus()`);
    for (let i = 0; i < 6; i++) {
      await press(page, "Tab", 8);
      const ring = await page.run(`() => [document.activeElement.id, getComputedStyle(document.activeElement).outlineStyle]`);
      if (ring[0]) assert.equal(ring[1], "solid", ring[0]);
    }
  }));

test("the composer grows with its text and keeps the reader's place", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    const page = await onlinePanel(run, openPage);
    const type = text => page.run(`async text => {
      const el = document.getElementById("text"); el.value = text; el.dispatchEvent(new Event("input")); await (${FRAMES})(); return el.rows;
    }`, text);
    assert.equal(await type("one"), 1);
    assert.equal(await type("1\n2\n3\n4"), 4);
    sees(await page.run(VIEW), "a follower beside a taller composer");
    assert.equal(await type("x\n".repeat(30)), 8, "the growth is capped");
    // A reader a little above the end is not moved by the measuring.
    await page.run(SCROLL, (await page.run(VIEW)).end - 80);
    const {top} = await page.run(VIEW);
    await type("x\n".repeat(31));
    assert.equal((await page.run(VIEW)).top, top);
  }));

test("the result of a send shows while the history is open", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    const page = await onlinePanel(run, openPage);
    // What is on screen and in the accessibility tree, and how often the live notice was filled.
    const look = async () => ({...await page.run(`() => {
      const el = document.getElementById("notice"), box = el.getBoundingClientRect();
      return {text:el.textContent, filled:window.filled,
        seen:box.height > 0 && el.contains(document.elementFromPoint(box.left + 24, box.top + box.height / 2))};
    }`), exposed:(await page.cdp("Accessibility.getFullAXTree")).nodes.filter(n => !n.ignored && n.role?.value === "status").length});
    await page.run(`() => {
      window.filled = 0;
      new MutationObserver(() => { if (document.getElementById("notice").textContent) window.filled++; })
        .observe(document.getElementById("notice"), {childList:true, characterData:true, subtree:true});
      const real = chrome.runtime.sendMessage.bind(chrome.runtime);
      chrome.runtime.sendMessage = msg => msg.type === "panel_send" ? new Promise(done => { window.answer = done; }) : real(msg);
    }`);
    for (const [reply, says] of [[null, /^No confirmation came back/], [{ok:false, error:"InvalidRequest"}, /^Not sent\. /],
      [{ok:false, key:"m", error:"Timeout"}, /^No confirmation came back/], [{ok:true, key:"m"}, /^Message sent\.$/]]) {
      await page.run(`() => { document.getElementById("text").value = "hello"; document.getElementById("composer").requestSubmit();
        window.filled = 0; document.getElementById("history-toggle").click(); }`);
      await page.run(`async reply => { window.answer(reply); await (${FRAMES})(); }`, reply);
      const open = await look();
      assert.match(open.text, says);
      // The connection status and the notice are the page's two status regions.
      assert.deepEqual([open.seen, open.exposed, open.filled], [true, 2, 1], JSON.stringify([reply, open]));
      await press(page, "Escape");
      const closed = await look();
      assert.deepEqual([closed.text, closed.seen, closed.filled], [open.text, true, 1], "closing says nothing again");
    }
  }));

test("the offline card sits above the composer and never covers the last message", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    for (const width of [320, 375]) {
      const page = await onlinePanel(run, openPage, width);
      const layout = () => page.run(`() => {
        const box = q => { const {top, bottom, left, right} = document.querySelector(q).getBoundingClientRect(); return {top, bottom, left, right}; };
        return {card:box("#status"), form:box("#composer"), field:box(".box"), last:box("#messages > :last-child"), list:box("main"), header:box("header"),
          radius:parseFloat(getComputedStyle(document.getElementById("status")).borderTopLeftRadius)};
      }`);
      for (const state of ["disconnected", "unconfigured", "architect_down", "architect_unknown"]) {
        await stateOf(page, state);
        const what = width + " px, " + state, on = await layout(), view = await page.run(VIEW);
        assert.ok(on.card.bottom <= on.form.top && on.form.top - on.card.bottom <= 24, says(what + " above the composer " + JSON.stringify(on), view));
        assert.ok(on.last.bottom <= on.card.top - 8 && on.list.bottom <= on.card.top, says(what + " covers the last message", view));
        assert.ok(on.card.top > on.header.bottom + 100 && on.radius >= 8, what + " is a card, not a band under the header");
        assert.deepEqual([on.card.left, on.card.right], [on.field.left, on.field.right], what + " lines up with the composer");
        sees(view, what);
        await run(PUSH, {thread:"t-1", reply_id:what});
        sees(await shows(page, what), "a reply beside the card, " + what);
        await stateOf(page, "online");
        sees(await page.run(VIEW), "the card gone, " + what);
      }
      // A reader who scrolled up stays there when the card comes and goes.
      await page.run(SCROLL, 200);
      for (const state of ["disconnected", "online"]) {
        await stateOf(page, state);
        stays(await page.run(VIEW), 200, width + " px, reading, " + state);
      }
    }
  }));

test("a draft stays visible and unchanged across a disconnect", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    const page = await onlinePanel(run, openPage);
    const look = () => page.run(`() => {
      const text = document.getElementById("text"), send = document.getElementById("send"), box = text.getBoundingClientRect();
      const {color, opacity} = getComputedStyle(text), at = send.getBoundingClientRect(), field = document.querySelector(".box").getBoundingClientRect();
      return {value:text.value, color, opacity, shown:document.elementFromPoint(box.left + 20, box.top + 8) === text, clipped:text.scrollHeight > text.clientHeight,
        off:[text.disabled, send.disabled], fill:getComputedStyle(send).backgroundColor,
        corner:field.right - at.right < 20 && field.bottom - at.bottom < 20 && at.top >= box.bottom - 1, tall:field.height};
    }`);
    await page.run(`() => { setText("Keep this draft\\nfor later"); }`);
    const before = await look();
    assert.deepEqual([before.value, before.off, before.clipped], ["Keep this draft\nfor later", [false, false], false]);
    assert.ok(before.corner && before.tall >= 96, JSON.stringify(before));
    await stateOf(page, "disconnected");
    const during = await look();
    assert.deepEqual(during, {...before, off:[true, true], fill:during.fill});
    assert.notEqual(during.fill, before.fill, "the send button turns grey");
    await stateOf(page, "online");
    assert.deepEqual(await look(), before);
  }));

const SETTLED = `() => chrome.storage.local.set({architect_panel:{seen:[], threads:[{id:"t-1", title:"Thread 1", created:1, messages:[
  {key:"a", role:"owner", text:"q", state:"answered", task_id:"pn-T01@1", at:1}, {key:"b", role:"architect", text:"r", task_id:"pn-T01@1", at:1},
  {key:"c", role:"owner", text:"s", state:"sending", at:1}, {key:"d", role:"owner", text:"w", state:"sent", task_id:"pn-T02@1", at:1},
  {key:"e", role:"owner", text:"t", state:"failed", error:"Timeout", at:1}, {key:"f", role:"owner", text:"n", state:"failed", error:"InvalidRequest", at:1}]}]}})`;
test("the line of a settled message is out of view and in reach", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(SETTLED);
    const page = await openPage("architect_panel.html", 375, 700);
    await page.cdp("Emulation.setFocusEmulationEnabled", {enabled:true});
    await until(page, "never loaded", v => v.selected === "Thread 1");
    await stateOf(page, "online");
    const look = () => page.run(`() => ({seen:[...document.querySelectorAll(".meta")].map(m => getComputedStyle(m).opacity === "1"),
      tops:[...document.querySelectorAll(".body")].map(b => b.getBoundingClientRect().top)})`);
    const quiet = await look();
    assert.deepEqual(quiet.seen, [false, false, true, true, true, true]);
    const {nodes} = await page.cdp("Accessibility.getFullAXTree");
    const spoken = nodes.filter(n => !n.ignored).map(n => n.name?.value);
    for (const line of ["You · answered · task pn-T01@1", "Architect · task pn-T01@1"]) assert.ok(spoken.includes(line), line);
    // A pointer on a message shows its line only; the keyboard shows them all; neither moves the text.
    const at = await page.run(`() => { const b = document.querySelectorAll(".body")[1].getBoundingClientRect(); return {x:b.left + 5, y:b.top + 5}; }`);
    await page.cdp("Input.dispatchMouseEvent", {type:"mouseMoved", ...at});
    assert.deepEqual(await look(), {...quiet, seen:[false, true, true, true, true, true]});
    await page.cdp("Input.dispatchMouseEvent", {type:"mouseMoved", x:5, y:5});
    await page.run(`() => document.getElementById("new-thread").focus()`);
    await press(page, "Tab");
    assert.equal(await page.run("() => document.activeElement.id"), "scroller");
    assert.deepEqual(await look(), {...quiet, seen:Array(6).fill(true)});
    // No line lies over the text of a message.
    const over = await page.run(`() => { const all = q => [...document.querySelectorAll(q)].map(e => e.getBoundingClientRect());
      return all(".meta").some(m => all(".body").some(b => m.top < b.bottom - 1 && b.top < m.bottom - 1)); }`);
    assert.equal(over, false);
  }));

test("a message that settles does not move a reader", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(`() => chrome.storage.local.set({architect_panel:{seen:[], threads:[{id:"t-1", title:"Thread 1", created:1,
      messages:Array.from({length:30}, (_, i) => ({key:"m-" + i, role:"owner", text:"message " + i, state:i ? "answered" : "sent", task_id:i ? "x" : "pn-T01@1", at:1}))}]}})`);
    const page = await openPage("architect_panel.html", 375, 700);
    await until(page, "opening did not show the latest message", v => v.endShown);
    await page.run(SCROLL, 300);
    const line = "() => document.querySelectorAll('.body')[8].getBoundingClientRect().top", before = await page.run(line);
    await run(PUSH, {thread:"t-1", reply_id:"settles it"});
    sees(await shows(page, "settles it"), "a reader who scrolled up", false);
    assert.equal(await page.run("() => document.querySelectorAll('.settled').length"), 31, "the first message settled");
    const after = await page.run(line);
    assert.ok(Math.abs(after - before) <= 1, "the text moved from " + before + " to " + after);
  }));

// The line of message `i` and the list, when a pointer rests on the part of the message that is on screen.
async function hovered(page, i) {
  const at = await page.run(`i => {
    const body = document.querySelectorAll(".body")[i].getBoundingClientRect(), list = document.querySelector("main").getBoundingClientRect();
    return {x:body.left + 5, y:(Math.max(body.top, list.top) + Math.min(body.bottom, list.bottom)) / 2};
  }`, i);
  await page.cdp("Input.dispatchMouseEvent", {type:"mouseMoved", ...at});
  return page.run(`i => {
    const meta = document.querySelectorAll(".meta")[i], line = meta.getBoundingClientRect(), list = document.querySelector("main").getBoundingClientRect();
    return {shown:getComputedStyle(meta).opacity === "1", height:line.height, inside:line.top >= list.top && line.bottom <= list.bottom,
      line:[line.top, line.bottom], list:[list.top, list.bottom]};
  }`, i);
}
const TALL = Array.from({length:80}, (_, i) => "line " + i).join("\n");
test("the line of a tall last reply lies inside the list", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    for (const width of [320, 375]) {
      const page = await onlinePanel(run, openPage, width);
      await run(PUSH, {thread:"t-1", reply_id:"tall", text:TALL});
      sees(await shows(page, TALL), "the end of a tall reply", false);
      const arrived = await hovered(page, 20);
      assert.ok(arrived.shown && arrived.height > 10 && arrived.inside, width + " px, arrived: " + JSON.stringify(arrived));
      await page.run(CLICK, "Thread 2");
      await shows(page, "message 0 of the thread");
      await page.run(CLICK, "Thread 1");
      await shows(page, TALL);
      const opened = await hovered(page, 20);
      assert.ok(opened.shown && opened.inside, width + " px, opened: " + JSON.stringify(opened));
    }
  }));

test("the line of the first message is not clipped", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    for (const width of [320, 375]) {
      const page = await onlinePanel(run, openPage, width);
      await page.run(SCROLL, 0);
      const first = await hovered(page, 0);
      assert.ok(first.shown && first.height > 10 && first.inside, width + " px: " + JSON.stringify(first));
    }
  }));

test("the message being read settles in place", {timeout:90000}, t =>
  withChromium(t, UNUSED, async ({run, openPage}) => {
    await run(`text => chrome.storage.local.set({architect_panel:{seen:[], threads:[{id:"t-1", title:"Thread 1", created:1,
      messages:Array.from({length:12}, (_, i) => ({key:"m-" + i, role:"owner", text:i ? "message " + i : text, state:i ? "answered" : "sent",
        task_id:i ? "x" : "pn-T01@1", at:1}))}]}})`, TALL);
    const page = await openPage("architect_panel.html", 375, 700);
    await until(page, "opening did not show the latest message", v => v.endShown);
    // The reader is in the middle of the text, so the top edge of the list cuts the message that settles.
    await page.run(SCROLL, 400);
    const look = () => page.run(`() => { const body = document.querySelector(".body").getBoundingClientRect(), list = document.querySelector("main").getBoundingClientRect();
      return {top:body.top, cut:body.top < list.top && body.bottom > list.top, settled:!!document.querySelector(".message").matches(".settled")}; }`);
    const before = await look();
    assert.deepEqual([before.cut, before.settled], [true, false]);
    await run(PUSH, {thread:"t-1", reply_id:"settles it"});
    await shows(page, "settles it");
    const after = await look();
    assert.deepEqual([after.cut, after.settled], [true, true]);
    assert.ok(Math.abs(after.top - before.top) <= 1, "the text moved from " + before.top + " to " + after.top);
  }));
