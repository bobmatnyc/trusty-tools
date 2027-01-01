// #14813: the page the Architect panel attaches to a message, in real Chromium with a temporary profile.
// Why: which tab is in front, what Chrome reports of a route change and how the composer lays out cannot be shown on a
//   fake browser.
// What: opens the panel, tells it that a second window is its own (a tab of the panel would be the page in front of
//   the window it is in), and answers its frames in the worker as the broker does. No native host is connected.
//   With TB_SHOTS=DIR it also writes a picture of each composer state there.
// Run: node --test crates/trusty-browser/tests/extension/test_panel_page.mjs
import assert from "node:assert/strict";
import {writeFile} from "node:fs/promises";
import {join} from "node:path";
import test from "node:test";
import {sleep, withChromium} from "./lib/chromium.mjs";

// Titles that try to pass for the panel: its own words after a made-up site, and characters that turn text round.
const RLO = "\u202e", PDI = "\u2069";
const TITLES = {"/long":"Synthetic ".repeat(30), "/fake":`Bank (bank.example). You cancelled the work on this page. ${PDI}${RLO}detnarg`, "/turn":RLO};
const PAGE = (path, host) => `<!doctype html><html lang="en"><title>${TITLES[path] ?? "Synthetic " + path.slice(1)}</title>
  <h1>${path}</h1>${path === "/frames" ? `<iframe src="http://localhost:${host.split(":")[1]}/one"></iframe><iframe src="/two"></iframe>` : ""}</html>`;
const SERVE = (req, res) => { res.writeHead(200, {"Content-Type":"text/html; charset=utf-8"}); res.end(PAGE(req.url, req.headers.host)); };
// The broker's side: `asked` holds every frame; `rows` is what panel_pages lists; `old` refuses what an older one does.
const BROKER = `() => {
  globalThis.fake = {asked:[], rows:[], ready:true, old:false};
  connection = {postMessage(frame) {
    fake.asked.push(frame);
    const answer = () => {
      if (frame.op === "panel_status") return {ok:true, configured:true, architect_live:true};
      if (frame.op === "panel_pages") return fake.old ? {ok:false, error:"InvalidOperation"} : {ok:true, ready:fake.ready, pages:fake.rows};
      if (frame.op !== "owner_panel_send") return {ok:true};
      const row_id = "row-" + fake.asked.length;
      if (frame.page) fake.rows.push({row_id, state:"waiting", error:null});
      return {ok:true, task_id:"pn-T01@1", row_id};
    };
    setTimeout(() => panel.response({id:frame.id, ...answer()}), 5);
  }};
  ready = true;
}`;
// A window with a tab for each address, the first in front; Chrome's own page is the last.
const WINDOW = `async urls => {
  const {id, tabs} = await chrome.windows.create({url:urls, focused:false});
  for (const tab of tabs) for (let i = 0; i < 100 && (await chrome.tabs.get(tab.id)).status !== "complete"; i++) await new Promise(r => setTimeout(r, 50));
  await chrome.tabs.update(tabs[0].id, {active:true});
  return {id, tabs:tabs.map(t => t.id)};
}`;
const FRONT = "async tab => { await chrome.tabs.update(tab, {active:true}); }";
const ROUTE = `async ({tab, to}) => { await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[to],
  func:to => { history.pushState({}, "", to); }}); }`;
const FRAMES = "op => fake.asked.filter(f => f.op === op)";
const RULE = "This gives the Architect, and one session it names, access to this page only, hidden content, field values such as passwords and the frames Trusty Browser can read included, for 30 minutes at most and not after it changes. Their other browser access stays as it is."; // #14814, #14815
const VIEW = `() => {
  const $ = id => document.getElementById(id), box = $("page"), button = $("page-toggle");
  return {shown:!box.hidden, title:$("page-title").textContent, site:$("page-site").textContent, note:$("page-note").textContent, frames:$("page-frames")?.textContent,
    named:[...document.querySelectorAll(".page-sent")].map(box => [...box.children].map(e => e.textContent)),
    button:button.hidden ? null : button.ariaLabel, text:$("text").value, notice:$("notice").textContent,
    states:[...document.querySelectorAll(".page-state")].map(p => p.textContent), sent:document.querySelectorAll(".message").length,
    canSend:!$("send").disabled};
}`;
async function until(page, what, ok) {
  let view;
  for (let i = 0; i < 100; i++) { view = await page.run(VIEW); if (ok(view)) return view; await sleep(50); }
  assert.fail(what + ": " + JSON.stringify(view));
}
const titled = (page, title) => until(page, "never showed " + title, v => v.title === title);
const type = (page, text) => page.run(`text => { document.getElementById("text").value = text; }`, text);
const submit = page => page.run(`() => document.getElementById("composer").requestSubmit()`);
const toggle = page => page.run(`() => document.getElementById("page-toggle").click()`);
const ask = page => page.run("() => AttachedPage.poll()");

// The panel of the window that holds `paths`; `more` is a second window.
async function opened({run, openPage, url}, paths = ["one", "two"], more = null, width = 375) {
  await run(BROKER);
  const urls = list => list.map(path => path.includes(":") ? path : url + path);
  const mine = await run(WINDOW, urls(paths)), other = more && await run(WINDOW, urls(more));
  const page = await openPage("architect_panel.html", width, 700);
  await page.onLoad(`chrome.windows.getCurrent = async () => ({id:${mine.id}});`);
  await page.reload();
  return {page, tabs:mine.tabs, other, run, url, host:new URL(url).host, frames:op => run(FRAMES, op)};
}
// With TB_SHOTS=DIR, a picture of the panel there.
async function shoot(page, name) {
  if (!process.env.TB_SHOTS) return;
  const {data} = await page.cdp("Page.captureScreenshot", {format:"png"});
  await writeFile(join(process.env.TB_SHOTS, name + ".png"), Buffer.from(data, "base64"));
}
const chromium = (name, body, options) => test(name, {timeout:120000}, t =>
  withChromium(t, null, body, {serve:SERVE, ...options}));

chromium("the composer follows the tab in front of its own window, and what it shows is what is sent", async env => {
  const {page, tabs, other, host, frames, url, run} = await opened(env, ["one", "two"], ["three", "four"]);
  const first = await titled(page, "Synthetic one");
  assert.deepEqual([first.site, first.button, first.canSend], [host, "Remove page", true]);
  assert.equal(first.note, RULE);
  // A tab of another window does not change this composer.
  await run(FRONT, other.tabs[1]);
  await sleep(400);
  assert.equal((await page.run(VIEW)).title, "Synthetic one");
  await run(FRONT, tabs[1]);
  await titled(page, "Synthetic two");
  await type(page, "look at this");
  assert.equal((await page.run(VIEW)).note, RULE, "the rule is there when the owner sends");
  await submit(page);
  const after = await until(page, "the message shows no page", v => v.states.length === 1 && v.states[0].includes("not opened"));
  assert.deepEqual([after.named, after.states], [[["Attached page", "Synthetic two", host]], ["The Architect has not opened it yet."]]);
  const [frame] = await frames("owner_panel_send");
  assert.deepEqual([frame.page.tab, frame.page.url, frame.page.title, frame.page.origin], [tabs[1], url + "two", "Synthetic two", new URL(url).origin]);
  assert.deepEqual(Object.keys(frame).sort(), ["id", "op", "page", "text", "thread", "told"]);
  assert.equal(frame.told, RULE, "the broker hears what was on the screen"); // #14815
});

chromium("a page that changed before the send sends nothing", async env => {
  const {page, tabs, frames, run} = await opened(env);
  await titled(page, "Synthetic one");
  // The panel hears of no change, as when the tab moves in the same moment as the click.
  const stale = {tab:() => run(FRONT, tabs[1]), route:() => run(ROUTE, {tab:tabs[1], to:"/two/route"})};
  await page.run(`() => { window.__ask = chrome.runtime.sendMessage; chrome.runtime.sendMessage = m =>
    m.type === "panel_page" ? new Promise(() => {}) : __ask.call(chrome.runtime, m); }`);
  for (const [what, change] of Object.entries(stale)) {
    await change();
    await sleep(300);
    await type(page, "for the page shown, " + what);
    await submit(page);
    const view = await until(page, what + " was not refused", v => v.text !== "" && /page or its frames changed/.test(v.notice));
    assert.deepEqual([view.title, view.text, view.sent], ["Synthetic two", "for the page shown, " + what, 0], what);
    assert.equal((await frames("owner_panel_send")).length, 0, what);
  }
  // The owner has seen the page that is there now; the same text goes with it.
  await submit(page);
  await until(page, "the second send did not go", v => v.states.length === 1);
  assert.match((await frames("owner_panel_send"))[0].page.url, /\/two\/route$/);
});

chromium("the owner takes the page off and puts it back", async env => {
  const {page, tabs, frames, run} = await opened(env);
  await titled(page, "Synthetic one");
  await toggle(page);
  const off = await page.run(VIEW);
  assert.deepEqual([off.title, off.site, off.button], ["No page attached", "", "Attach page"]);
  // Another tab does not put a page back by itself.
  await run(FRONT, tabs[1]);
  await sleep(400);
  assert.equal((await page.run(VIEW)).title, "No page attached");
  await type(page, "plain");
  await submit(page);
  await until(page, "the plain message was not sent", v => v.sent === 1 && v.canSend);
  const [frame] = await frames("owner_panel_send");
  assert.deepEqual(Object.keys(frame).sort(), ["id", "op", "text", "thread"]);
  assert.deepEqual((await page.run(VIEW)).states, []);
  await toggle(page);
  assert.equal((await titled(page, "Synthetic two")).button, "Remove page");
});

chromium("the composer says why a page cannot be attached, and a plain message still goes", async env => {
  const {page, tabs, frames, run} = await opened(env, ["one", "chrome://version/"]);
  await titled(page, "Synthetic one");
  await run(FRONT, tabs[1]);
  const closed = await titled(page, "No page attached");
  assert.deepEqual([closed.note, closed.button], ["Trusty Browser cannot read this page. On a website, select Connect in its popup.", null]);
  await run(FRONT, tabs[0]);
  await titled(page, "Synthetic one");
  const cases = [["fake.ready = false", /No Architect session may open pages yet/], ["fake.old = true", /Update Trusty Browser/]];
  for (const [change, note] of cases) {
    await run(`() => { ${change}; }`);
    await ask(page);
    assert.match((await until(page, change, v => note.test(v.note))).title, /^No page attached$/);
  }
  await type(page, "plain");
  await submit(page);
  await until(page, "the plain message was not sent", v => v.sent === 1);
  assert.equal("page" in (await frames("owner_panel_send"))[0], false, "an older broker gets the frame it knows");
});

chromium("the panel says what became of a message's page", async env => {
  const {page, tabs, run} = await opened(env);
  await titled(page, "Synthetic one");
  await type(page, "look");
  await submit(page);
  const says = async (what, text) => { await ask(page); await until(page, what, v => v.states[0]?.includes(text)); };
  const row = (state, error = null) => run(`([state, error]) => { Object.assign(fake.rows[0], {state, error}); }`, [state, error]);
  await says("sent", "The Architect has not opened it yet.");
  await row("waiting", "TabClaimed");
  await says("claimed", "Another session is working in this tab");
  await row("opened");
  await says("opened", "The Architect opened it.");
  // #14815: handed to another session, and its work there over.
  const handed = (state, error) => run("row => { Object.assign(fake.rows[0], row); }", {state, error, session:"helper-1"});
  await handed("handed", null);
  await says("handed over", "The Architect handed it to the session helper-1, which holds it now.");
  await run("() => { delete fake.rows[0].session; }");
  await row("opened");
  await says("opened again", "The Architect opened it.");
  // No poll: the panel hears of the route change itself.
  await run(ROUTE, {tab:tabs[0], to:"/one/route"});
  await until(page, "a route change was not told", v => v.states[0].includes("The tab shows another page now"));
  await row("ended", "UserCancelled");
  await says("cancelled", "You cancelled the work on this page.");
  // The reason stays when the broker forgets the row.
  await run("() => { fake.rows.length = 0; }");
  await says("forgotten", "You cancelled the work on this page.");
  await type(page, "again");
  await submit(page);
  await until(page, "the second message was not sent", v => v.states.length === 2 && v.canSend);
  await run("async tab => { await chrome.tabs.remove(tab); }", tabs[0]);
  await until(page, "a closed tab was not told", v => v.states[1].includes("The tab was closed"));
  await run("() => { fake.rows.length = 0; }");
  await ask(page);
  await until(page, "a broker restart was not told", v => v.states[1].includes("Trusty Browser restarted"));
});

chromium("a title cannot pass for the panel's own words", async env => {
  const {page, host, run} = await opened(env, ["fake", "turn"]);
  const title = "Bank (bank.example). You cancelled the work on this page. detnarg";
  const shown = await until(page, "never showed the page", v => v.title.startsWith("Bank"));
  assert.deepEqual([shown.title, shown.site], [title, host], "no character that turns text round");
  await type(page, "look");
  await submit(page);
  const sent = await until(page, "the message shows no page", v => v.named.length === 1);
  assert.deepEqual([sent.named, sent.states], [[["Attached page", title, host]], ["The Architect has not opened it yet."]]);
  await run("() => { fake.rows[0].state = 'opened'; }");
  await ask(page);
  await until(page, "opened was not told", v => v.states[0] === "The Architect opened it.");
  // Each on lines of its own, left to right, and the state outside the box that holds what the page says.
  const lines = await page.run(`() => {
    const box = document.querySelector(".page-sent"), state = document.querySelector(".page-state"), rect = e => e.getBoundingClientRect();
    return {tops:[...box.children, state].map(e => rect(e).top), display:[...box.children].map(e => getComputedStyle(e).display),
      inside:box.contains(state), below:rect(state).top >= rect(box).bottom, border:getComputedStyle(box).borderTopWidth,
      tags:[...box.children].map(e => e.localName), composer:[...document.querySelectorAll(".page-name > *")].map(e => [e.localName, getComputedStyle(e).display])};
  }`);
  assert.deepEqual([...lines.tops].sort((a, b) => a - b), lines.tops);
  assert.equal(new Set(lines.tops).size, 4);
  assert.deepEqual([lines.display, lines.inside, lines.below, lines.border, lines.tags],
    [["block", "block", "block"], false, true, "1px", ["span", "bdi", "bdi"]]);
  assert.deepEqual(lines.composer, [["bdi", "block"], ["bdi", "block"]]);
  await shoot(page, "message-title-like-the-panel");
});

chromium("the composer says how many sites have frames that stay closed", async env => {
  const {page, tabs, run} = await opened(env, ["one", "frames"]);
  assert.equal((await titled(page, "Synthetic one")).frames, "");
  await run(FRONT, tabs[1]);
  const seen = await titled(page, "Synthetic frames");
  assert.equal(seen.frames, "The Architect cannot read the frames of 1 other site in this page.");
  assert.equal(seen.note, RULE);
  await shoot(page, "composer-closed-frames");
  // The page is sent without the count: the frame has the five fields the broker takes.
  await type(page, "look");
  await submit(page);
  await until(page, "the message shows no page", v => v.states.length === 1);
  for (const [denied, words] of [[3, "3 other sites"], [20, "20 or more other sites"], [null, "could not check the frames"]]) {
    await page.run("denied => { AttachedPage.show({page:AttachedPage.attached(), denied}); }", denied);
    assert.ok((await page.run(VIEW)).frames.includes(words), words);
  }
});

// Adds a frame of another site to the page in `tab`, or with `off` removes them all. Chrome reports neither.
const FRAME = `async ({tab, src, off}) => { await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[src ?? null, !!off],
  func:async (src, off) => {
    if (off) for (const frame of [...document.querySelectorAll("iframe")]) frame.remove();
    if (src) await new Promise(done => { const frame = document.createElement("iframe"); frame.onload = done; frame.src = src; document.body.append(frame); });
  }}); }`;
const ONE = "The Architect cannot read the frames of 1 other site in this page.";

chromium("the frames line corrects itself while the owner writes, without a tab event", async env => {
  const {page, tabs, url, run} = await opened(env, ["one"]);
  assert.equal((await titled(page, "Synthetic one")).frames, "");
  await sleep(500);
  await type(page, "half a sentence");
  const events = "() => { globalThis.__tabs = 0; for (const on of ['onUpdated', 'onActivated']) chrome.tabs[on].addListener(() => { __tabs++; }); }";
  await run(events);
  const within = async (want, what) => {
    let view;
    for (let i = 0; i < 170; i++) { view = await page.run(VIEW); if (view.frames === want) break; await sleep(100); }
    assert.deepEqual([view.frames, view.text], [want, "half a sentence"], what);
  };
  await run(FRAME, {tab:tabs[0], src:url.replace("127.0.0.1", "localhost") + "one"});
  await within(ONE, "added");
  await run(FRAME, {tab:tabs[0], off:true});
  await within("", "removed");
  assert.equal(await run("() => __tabs"), 0, "Chrome told of neither");
});

chromium("a send whose frames line is not true any more is refused with the new line", async env => {
  const {page, tabs, url, frames, run} = await opened(env, ["one"]);
  await titled(page, "Synthetic one");
  await sleep(500);
  const far = url.replace("127.0.0.1", "localhost") + "one";
  // The panel hears of no change, as in the seconds before its next poll.
  await page.run(`() => { window.__ask = chrome.runtime.sendMessage; chrome.runtime.sendMessage = m =>
    m.type === "panel_page" ? new Promise(() => {}) : __ask.call(chrome.runtime, m); }`);
  for (const [what, change, line] of [["added", {src:far}, ONE], ["removed", {off:true}, ""]]) {
    await run(FRAME, {tab:tabs[0], ...change});
    await type(page, "frame " + what);
    await submit(page);
    const view = await until(page, what + " was not refused", v => v.text !== "" && /frames changed/.test(v.notice));
    assert.deepEqual([view.frames, view.title, view.note, view.text, view.sent], [line, "Synthetic one", RULE, "frame " + what, 0], what); // #14960: `note` names the reason.
    assert.equal((await frames("owner_panel_send")).length, 0, what);
  }
  await run(FRAME, {tab:tabs[0], src:far});
  await submit(page);
  await until(page, "the line is not back", v => v.frames === ONE && v.text !== "");
  // The owner has seen the line; the same text goes, and the broker's frame keeps its fields.
  await submit(page);
  await until(page, "the second send did not go", v => v.states.length === 1);
  const [frame] = await frames("owner_panel_send");
  assert.deepEqual([Object.keys(frame).sort(), Object.keys(frame.page).sort()],
    [["id", "op", "page", "text", "thread", "told"], ["document", "origin", "tab", "title", "url"]]);
});

chromium("the attached page fits a narrow panel, in words a screen reader gets", async env => {
  const {page, tabs, run} = await opened(env, ["one", "long", "chrome://version/"]);
  await titled(page, "Synthetic one");
  const shot = name => shoot(page, name);
  const fits = what => page.run(`() => {
    const bad = [document.documentElement, document.body, ...document.querySelectorAll("#composer, #composer *")].filter(e => !e.closest("svg"))
      .filter(e => e.getBoundingClientRect().right > innerWidth + 1 || (getComputedStyle(e).textOverflow !== "ellipsis" && e.clientWidth && e.scrollWidth > e.clientWidth + 1));
    const rect = id => document.getElementById(id).getBoundingClientRect(), text = rect("text"), box = rect("page"), send = rect("send"), note = rect("page-note");
    return {bad:bad.map(e => e.tagName + "#" + e.id), above:box.bottom <= text.top + 1, inView:note.top >= 0 && send.bottom <= innerHeight, button:rect("page-toggle").height};
  }`).then(seen => assert.deepEqual([seen.bad, seen.above, seen.inView], [[], true, true], what));
  for (const width of [320, 375]) {
    await page.cdp("Emulation.setDeviceMetricsOverride", {width, height:700, deviceScaleFactor:2, mobile:false});
    await run(FRONT, tabs[0]);
    await titled(page, "Synthetic one");
    await fits("attached " + width);
    if (width === 375) await shot("composer-attached");
    const {nodes} = await page.cdp("Accessibility.getFullAXTree");
    const named = (role, name) => nodes.some(n => !n.ignored && n.role?.value === role && n.name?.value === name);
    assert.ok(named("group", "Attached page") && named("button", "Remove page"), "the group and its button have names");
    await toggle(page);
    await fits("removed " + width);
    if (width === 375) await shot("composer-removed");
    await toggle(page);
    await run(FRONT, tabs[1]);
    await until(page, "never showed the long title", v => v.title.length > 190);
    await fits("long " + width);
    await run(FRONT, tabs[2]);
    await titled(page, "No page attached");
    await fits("cannot attach " + width);
    if (width === 375) await shot("composer-cannot-attach");
  }
});
