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
const SCROLL = `async top => { document.querySelector("main").scrollTop = top; await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))); }`;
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
