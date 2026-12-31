// #14813: the in-page guard of a click on an attached page, and the owner who uses the same tab, in real Chromium.
// Why: which event reaches which frame, and what a press on the Cancel button meets, cannot be shown on a fake browser.
// What: the guard stops the agent's own press on another address, in a same-origin frame too, and nothing else: the
//   user's Cancel works wherever the banner is, and the owner's clicks arrive. A press it did not see is an unknown
//   outcome. The checks inside the injected functions hold when the page's own handler changes the route.
// Run: node --test crates/trusty-browser/tests/extension/test_attached_guard.mjs
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import test from "node:test";
import {ASK, BUTTON} from "./lib/cancel_under.mjs";
import {BLOCKED, PRELUDE} from "./lib/cancel_live.mjs";
import {OPEN, sleep, withChromium} from "./lib/chromium.mjs";

const PAGE = readFileSync(new URL("fixtures/attached_guard.html", import.meta.url));
// The page of another site logs into its own title; `/new` is a new document of the same site.
const OTHER = `<!doctype html><title>other</title><body style="margin:0"><button style="width:100vw;height:100vh">B</button>
  <script>const log = []; for (const type of ["mousedown", "mouseup", "click"]) addEventListener(type, () => log.push(type), true);</script>`;
// `/told` is a page of another site that tells the server of each press; `told` counts them.
const TELLS = `<!doctype html><body style="margin:0;height:100vh"><script>
  for (const type of ["pointerdown", "mousedown", "mouseup", "click"]) addEventListener(type, () => fetch("/press"), true);</script>`;
let told = 0;
const SERVE = (req, res) => {
  if (req.url === "/press") told++;
  res.writeHead(200, {"Content-Type":"text/html; charset=utf-8"});
  res.end(req.url === "/told" ? TELLS : req.headers.host.startsWith("localhost") || req.url === "/new" ? OTHER : PAGE);
};
const chromium = (name, body) => test(name, {timeout:120000}, t => withChromium(t, null, body, {serve:SERVE, prelude:PRELUDE}));

const HERE = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, func:() => location.href}))
  .map(hit => ({document:hit.documentId, url:hit.result}))[0]`;
const VIEW = `async tab => ({...(await chrome.scripting.executeScript({target:{tabId:tab}, func:() => ({css_width:innerWidth,
  css_height:innerHeight, device_pixel_ratio:devicePixelRatio, scroll_x:scrollX, scroll_y:scrollY})}))[0].result,
  zoom:await chrome.tabs.getZoom(tab)})`;
// Calls one of the fixture's functions, or reads what it holds, in the page's own world.
const IN_PAGE = `async ({tab, what, args}) => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[what, args],
  func:async (what, args) => {
    if (what === "arm") { armed = args[0]; return null; }
    if (what === "reset") { log.length = 0; return null; }
    if (what === "top") { scrollTo(0, 0); return null; }
    if (what === "log") return [...log];
    if (what === "text") return $(args[0]).value ?? $(args[0]).textContent;
    if (what === "checked") return $("check").checked;
    return (await ({go, dialog, cover, framed, nested})[what](...args)) ?? null;
  }}))[0].result`;
// Sets the guard by hand, as `guarded` does, at `point`.
const GUARD = `async ({tab, url, point}) => (await chrome.scripting.executeScript({target:{tabId:tab},
  func:TrustyPin.pageGuard, args:[url, point]}))[0].result`;
// Runs `first` in the worker just before the CDP command that `at` names, by its event type or method, reaches Chrome.
const BEFORE = first => `async ({tab, at, arg}) => {
  const send = globalThis.__send ??= chrome.debugger.sendCommand.bind(chrome.debugger), first = ${first};
  let done = false;
  chrome.debugger.sendCommand = async (target, method, params) => {
    if (at && !done && (params?.type === at || method === at)) { done = true; await first(tab, arg); }
    return send(target, method, params);
  };
}`;
const INTO_PAGE = BEFORE(`(tab, arg) => chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[arg],
  func:async ({route, cover:src}) => { if (route) go(route); if (src !== undefined) await cover(src); }})`);
const NAVIGATE = BEFORE(`async (tab, url) => {
  await chrome.tabs.update(tab, {url});
  for (let i = 0; i < 200; i++) {
    const now = await chrome.tabs.get(tab);
    if (now.url === url && now.status === "complete") return;
    await new Promise(done => setTimeout(done, 20));
  }
  throw new Error("never arrived");
}`);
const HOLD = BEFORE("() => new Promise(done => { globalThis.__letGo = done; globalThis.__held = true; })");

const SAVE = {x:380, y:74}, NAV = {x:380, y:114}, FIELD = {x:380, y:154}, LABEL = {x:320, y:270}, IN_SAME = {x:640, y:180},
  IN_SMALL = {x:170, y:120}, IN_DIALOG = {x:380, y:214};
// The page in front, with Chrome's debugger bar and the banner already there.
async function attached({run, url}, path = "") {
  const {tab} = await run(OPEN, url + path);
  await run("async tab => { await chrome.tabs.update(tab, {active:true}); }", tab);
  await sleep(500);
  const pin = await run(HERE, tab);
  const ask = (op, fields = {}) => run(ASK, {op, tab, document:pin.document, pin, ...fields});
  const page = (what, ...args) => run(IN_PAGE, {tab, what, args});
  const at = async (point, op = "page_click_at", more = {}) =>
    ask(op, {...point, metrics:await run(VIEW, tab), dialog:"dismiss", ...more});
  const seen = await ask("page_read", {scope_ref:null, max_chars:50000, viewport_only:false, include_text:false, attributes:true});
  assert.equal(seen.ok, true, JSON.stringify(seen));
  const ref = id => seen.result.elements.find(e => e.id === id)?.ref;
  await at(SAVE);
  await sleep(1200);
  await page("reset");
  return {tab, pin, ask, at, page, ref, url};
}
const outcome = got => [got.error, got.reason];
const MOVED = ["OutcomeUnknown", "page_moved"], NOTHING = ["DocumentChanged", undefined];

chromium("the user's Cancel works while a guarded click runs, wherever the banner is", async ({run, press, url}) => {
  for (const kind of ["plain", "open", "closed"]) {
    const p = await attached({run, url}, kind);
    await p.page("dialog", kind, 2500);
    await sleep(900); // The banner moves into the dialog.
    const button = await run(BUTTON, p.tab);
    assert.deepEqual([button?.onTop, button?.home], [true, kind === "plain" ? "html" : "dialog"], kind);
    const work = p.at(IN_DIALOG);
    await sleep(900);
    await press(new URL("/slow", url).href, button);
    const got = await work;
    assert.deepEqual(outcome(got), ["OutcomeUnknown", "user_cancelled"], kind + ": " + JSON.stringify(got));
    assert.equal(await run(BLOCKED, p.tab), true, kind);
    await run("tab => chrome.tabs.remove(tab)", p.tab);
  }
});

chromium("the user's Cancel works at the agent's own point", async ({run, press, url}) => {
  for (const kind of ["plain", "open", "closed"]) {
    const p = await attached({run, url}, kind);
    await p.page("dialog", kind, 0);
    await sleep(900);
    const {x, y} = await run(BUTTON, p.tab);
    assert.deepEqual(await run(GUARD, {tab:p.tab, url:p.pin.url, point:{x, y}}), {ok:true}, kind);
    await p.page("go", "/two");
    await press(new URL("/two", url).href, {x, y});
    await sleep(500);
    assert.equal(await run(BLOCKED, p.tab), true, kind);
    await run("tab => chrome.tabs.remove(tab)", p.tab);
  }
});

chromium("the owner's clicks reach the new route while the agent's click ends, in the page and in its frames", async ({run, press, url}) => {
  const p = await attached({run, url});
  // The click is done and changed the route; the op is held before it takes the guard away.
  await run(HOLD, {tab:p.tab, at:"Runtime.evaluate"});
  const work = p.at(NAV);
  work.catch(() => {}); // Awaited at the end; an earlier failure must keep its own name.
  for (let i = 0; i < 100 && !await run("() => globalThis.__held === true"); i++) await sleep(20);
  const there = new URL("/nav", url).href;
  assert.equal((await run(HERE, p.tab)).url, there);
  await p.page("reset");
  for (const point of [SAVE, IN_SAME, IN_SMALL, SAVE]) await press(there, point);
  const log = await p.page("log");
  await run("() => { __letGo(); }");
  assert.deepEqual(log.filter(line => line.startsWith("click")), ["save", "in-same", "in-small", "save"].map(id => `click ${id} /nav`));
  const got = await work;
  assert.equal(got.ok, true, JSON.stringify(got));
  await run(HOLD, {tab:p.tab, at:null});
  assert.deepEqual(outcome(await p.ask("page_click", {ref:p.ref("save"), dialog:"dismiss"})), NOTHING, "the next one is refused");
});

chromium("a frame that is not under the agent's point lets every event pass", async ({run, press, url}) => {
  const p = await attached({run, url});
  // The point has the numbers that the button in the frame has there, and lies on `field` in the page.
  const point = {x:IN_SAME.x - 480, y:IN_SAME.y - 60};
  assert.deepEqual(await run(GUARD, {tab:p.tab, url:p.pin.url, point}), {ok:true});
  await p.page("go", "/two");
  await press(new URL("/two", url).href, IN_SAME);
  assert.ok((await p.page("log")).includes("click in-same /two"));
  assert.deepEqual(await run(GUARD, {tab:p.tab, url:null, point:null}), {ok:true, passed:0, stopped:0, late:false});
});

chromium("the agent's press on a changed route is stopped in the page and in its frames", async ({run, url}) => {
  const p = await attached({run, url});
  for (const [what, point] of [["page", SAVE], ["frame", IN_SAME], ["scaled frame", IN_SMALL]]) {
    await p.page("go", p.pin.url);
    assert.equal((await p.at(point)).ok, true, what);
    await p.page("reset");
    await run(INTO_PAGE, {tab:p.tab, at:"mousePressed", arg:{route:"/raced"}});
    const got = await p.at(point);
    await run(INTO_PAGE, {tab:p.tab, at:null});
    assert.deepEqual(outcome(got), NOTHING, what + ": " + JSON.stringify(got));
    assert.deepEqual(await p.page("log"), [], what);
  }
});

chromium("a click whose handler changes the route is a click, also on a label", async ({run, url}) => {
  const p = await attached({run, url});
  assert.equal((await p.at(NAV)).ok, true);
  await p.page("go", p.pin.url);
  await p.page("arm", "label");
  const got = await p.at(LABEL);
  assert.equal(got.ok, true, JSON.stringify(got));
  assert.equal(await p.page("checked"), true, "the label's control got its click");
});

chromium("a press that lands in a frame made after the guard is an unknown outcome", async ({run, url}) => {
  const p = await attached({run, url}), far = url.replace("127.0.0.1", "localhost");
  for (const [what, arg] of [["another route", {route:"/raced", cover:""}], ["the same route", {cover:""}],
    ["another site", {route:"/raced", cover:far}]]) {
    await run(INTO_PAGE, {tab:p.tab, at:"mousePressed", arg});
    const got = await p.at(SAVE);
    await run(INTO_PAGE, {tab:p.tab, at:null});
    assert.deepEqual(outcome(got), MOVED, what + ": " + JSON.stringify(got));
    if (arg.cover === "") assert.ok((await p.page("log")).some(line => line.startsWith("mousedown cover")), what);
    await run(`async ({tab, url}) => { await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[url],
      func:url => { document.getElementById("cover").remove(); go(url); log.length = 0; }}); }`, {tab:p.tab, url:p.pin.url});
  }
});

chromium("a press that a new document gets is an unknown outcome", async ({run, url}) => {
  const p = await attached({run, url});
  await run(NAVIGATE, {tab:p.tab, at:"mousePressed", arg:url + "new"});
  const got = await p.at(SAVE);
  assert.deepEqual(outcome(got), MOVED, JSON.stringify(got));
  assert.deepEqual(await p.page("log"), ["mousedown"], "one press, and no release after it");
});

chromium("a guard that nobody ends lets go after 6 seconds", async ({run, press, url}) => {
  const p = await attached({run, url}), there = new URL("/two", url).href;
  assert.deepEqual(await run(GUARD, {tab:p.tab, url:p.pin.url, point:SAVE}), {ok:true});
  await p.page("go", "/two");
  await press(there, SAVE);
  assert.deepEqual(await p.page("log"), [], "at the agent's point it still stands");
  await sleep(6200);
  await press(there, SAVE);
  assert.ok((await p.page("log")).includes("click save /two"));
});

chromium("a coordinate click on a frame of another site sends no press", async ({run, url}) => {
  const p = await attached({run, url});
  await p.page("cover", url.replace("127.0.0.1", "localhost"));
  await run(`() => { globalThis.__input = []; const send = chrome.debugger.sendCommand.bind(chrome.debugger);
    chrome.debugger.sendCommand = (target, method, params) => { if (method.startsWith("Input.")) __input.push(params.type); return send(target, method, params); }; }`);
  for (const [op, more] of [["page_click_at", {}], ["page_type_at", {text:"typed"}]]) {
    const got = await p.at(SAVE, op, more);
    assert.deepEqual([got.error, got.cause], ["NotAllowedOnAttachedPage", "cross_origin_frame"], JSON.stringify(got));
  }
  assert.deepEqual(await run("() => __input"), []);
});

chromium("text does not go in when the click before it, or the edit's own event, changed the route", async ({run, url}) => {
  const p = await attached({run, url});
  await p.page("arm", "field");
  const typed = await p.at(FIELD, "page_type_at", {text:"typed"});
  assert.deepEqual(outcome(typed), MOVED, JSON.stringify(typed));
  assert.equal(await p.page("text", "field"), "before");
  for (const id of ["editor", "linked"]) {
    await p.page("go", p.pin.url);
    await p.page("arm", id);
    const got = await p.ask("page_replace_text", {ref:p.ref(id), find:"old", replace:"new", occurrence:null});
    assert.deepEqual(outcome(got), MOVED, id + ": " + JSON.stringify(got));
    assert.equal(await p.page("text", id), "old words", id);
  }
});

chromium("a hover ends where the page changes its address", async ({run, url}) => {
  const p = await attached({run, url});
  // Between the worker's check and the injected function: nothing runs.
  await run(`async tab => {
    const inject = globalThis.__inject = chrome.scripting.executeScript.bind(chrome.scripting);
    chrome.scripting.executeScript = async (...args) => {
      if (args[0].func?.name === "pageHover") {
        chrome.scripting.executeScript = inject;
        await inject({target:{tabId:tab}, world:"MAIN", func:() => go("/raced")});
      }
      return inject(...args);
    };
  }`, p.tab);
  const hovers = async () => (await p.page("log")).filter(line => line.includes("hov"));
  assert.deepEqual(outcome(await p.ask("page_hover", {ref:p.ref("hov1")})), NOTHING);
  assert.deepEqual(await hovers(), []);
  // Between its leave and its enter events: the second element gets none.
  await p.page("go", p.pin.url);
  assert.equal((await p.ask("page_hover", {ref:p.ref("hov1")})).ok, true);
  await p.page("reset");
  await p.page("arm", "hov1");
  const got = await p.ask("page_hover", {ref:p.ref("hov2")});
  assert.deepEqual(outcome(got), MOVED, JSON.stringify(got));
  assert.deepEqual(await hovers(), ["mouseout hov1 /"]);
});

// Off the frame's centre, which a half turn and a mirror leave where it is.
const IN_FRAMED = {x:480 + 150 + 60, y:120 + 100 + 30};
const TURNED = ["rot3", "rot30", "rot180", "skew", "mirror", "rotate property", "scale property", "offset-path", "ancestor",
  "perspective", "outer frame", "around a shadow root", "slot in a closed root", "svg"];
const STRAIGHT = ["bordered", "zoom", "larger", "moved", "scaled ancestor", "in a closed root"];

for (const kind of [...TURNED, ...STRAIGHT]) {
  chromium("a frame, " + kind + ": the click is ok on the attached address and stopped on another", async ({run, press, url}) => {
    const p = await attached({run, url});
    await p.page("framed", kind);
    await sleep(300);
    const seen = await p.ask("page_read", {scope_ref:null, max_chars:50000, viewport_only:false, include_text:false, attributes:true});
    const ref = seen.result.elements.find(e => e.id === "in")?.ref, clicks = async () => (await p.page("log")).filter(line => line.startsWith("click"));
    // A read does not enter a closed root, so nothing in there has a ref.
    assert.equal(ref === undefined, kind === "in a closed root");
    const results = {}, ok = [true, undefined, ["click in /"]];
    for (const [op, act] of [["page_click_at", () => p.at(IN_FRAMED)], ...(ref ? [["page_click", () => p.ask("page_click", {ref, dialog:"dismiss"})]] : [])]) {
      await p.page("reset");
      const got = await act();
      results[op] = [got.ok, got.error, await clicks()];
      await p.page("top"); // A click on a ref scrolls to it.
    }
    await p.page("reset");
    await run(INTO_PAGE, {tab:p.tab, at:"mousePressed", arg:{route:"/raced"}});
    const raced = await p.at(IN_FRAMED);
    await run(INTO_PAGE, {tab:p.tab, at:null});
    results.raced = [...outcome(raced), await p.page("log")];
    assert.deepEqual(results, {page_click_at:ok, ...(ref ? {page_click:ok} : {}), raced:[...NOTHING, []]});
    // The owner, while the agent clicked elsewhere: this frame is not under its point.
    await p.page("go", p.pin.url);
    assert.deepEqual(await run(GUARD, {tab:p.tab, url:p.pin.url, point:SAVE}), {ok:true});
    await p.page("go", "/two");
    await press(new URL("/two", url).href, IN_FRAMED);
    assert.deepEqual(await clicks(), ["click in /two"], "the owner's click");
    // The agent's point is in the frame: the owner's click beside it arrives when the point can be placed; one outside
    //   the frame always does.
    await p.page("go", p.pin.url);
    assert.deepEqual(await run(GUARD, {tab:p.tab, url:p.pin.url, point:IN_FRAMED}), {ok:true});
    await p.page("go", "/two");
    await p.page("reset");
    await press(new URL("/two", url).href, {x:IN_FRAMED.x - 40, y:IN_FRAMED.y});
    await press(new URL("/two", url).href, SAVE);
    assert.deepEqual(await clicks(), [...(STRAIGHT.includes(kind) ? ["click in /two"] : []), "click save /two"]);
  });
}

// The other site tells of a press a moment later; `settled` waits until no more comes for a second.
async function settled() {
  for (let before = -1; before !== told;) { before = told; await sleep(1000); }
}
const REFUSED = ["NotAllowedOnAttachedPage", "cross_origin_frame"];
// Clicks on a grid over a frame of this site that holds a frame of another site, `into` it in the way `nested` names.
async function grid(p, {url, press}, kind, into) {
  const points = await p.page("nested", kind, into, url.replace("127.0.0.1", "localhost") + "told");
  assert.ok(points.length > 20, "points on the frame: " + points.length);
  // The owner's own clicks show that the grid meets the other site's frame and that its presses are counted.
  told = 0;
  for (let i = 0; i < 5 && !told; i++) {
    for (const point of points) await press(p.pin.url, point);
    await settled();
  }
  assert.ok(told > 0, "the owner's click reaches the other site");
  told = 0;
  const replies = [];
  for (const point of points) {
    replies.push(await Promise.race([p.at(point), sleep(20000).then(() => ({error:"no answer in 20 s"}))]));
    if (replies.at(-1).error?.startsWith("no answer")) break;
  }
  await settled();
  return {pressed:told, replies};
}
for (const [kind, into] of [["rot30", "page"], ["mirror", "page"], ["skew", "page"], ["rot180", "page"], ["mirror", "deeper"],
  ["outer frame", "page"], ["mirror", "open"], ["mirror", "closed"], ["mirror", "embed"]]) {
  chromium("a frame of another site in a turned frame gets no press: " + kind + ", " + into, async ({run, press, url}) => {
    const {pressed, replies} = await grid(await attached({run, url}), {url, press}, kind, into);
    const others = replies.filter(got => got.error !== REFUSED[0] || got.cause !== REFUSED[1]);
    assert.deepEqual([pressed, others.length], [0, 0], `of ${replies.length} clicks, first other reply: ${JSON.stringify(others[0])}`);
  });
}

const refusals = ({pressed, replies}) => [pressed, replies.filter(got => got.error === REFUSED[0] && got.cause === REFUSED[1]).length,
  replies.find(got => got.error !== REFUSED[0])?.error ?? replies.find(got => got.ok)?.result];
for (const [title, kind] of [["a walk that does not end refuses the click", "32 shadow roots"],
  ...["parentElement", "assignedSlot", "parentElement inside", "assignedSlot inside", "namespaceURI", "ownerDocument", "getRootNode", "localName"]
    .map(name => ["a form field cannot hide a turned frame: " + name, "field " + name]),
  ["page CSS that turns the content box of a details element does not hide a turned frame", "turned details"],
  ["names of forms in the document change nothing for the guard", "names"]]) {
  chromium(title, async ({run, press, url}) => {
    const got = await grid(await attached({run, url}), {url, press}, kind, "page");
    assert.deepEqual(refusals(got), [0, got.replies.length, undefined]);
  });
}

chromium("a click in a frame under 20 shadow roots is ok", async ({run, url}) => {
  const p = await attached({run, url});
  await p.page("framed", "20 shadow roots");
  await sleep(300);
  assert.equal((await p.at(IN_FRAMED)).ok, true);
  assert.ok((await p.page("log")).includes("click in /"));
});

chromium("a click on a ref in a turned frame that holds a frame of another site is refused", async ({run, url}) => {
  const p = await attached({run, url});
  await p.page("nested", "mirror", "page", url.replace("127.0.0.1", "localhost") + "told");
  const seen = await p.ask("page_read", {scope_ref:null, max_chars:50000, viewport_only:false, include_text:false, attributes:true});
  told = 0;
  const got = await p.ask("page_click", {ref:seen.result.elements.find(e => e.id === "in").ref, dialog:"dismiss"});
  await settled();
  assert.deepEqual([got.error, got.cause, told], [...REFUSED, 0], JSON.stringify(got));
});

for (const [where, kind] of [["a closed shadow root", "in a closed root"], ["a plain details element", "plain details"]])
chromium("a frame of another site in " + where + " gets no press", async ({run, press, url}) => {
  const {pressed, replies} = await grid(await attached({run, url}), {url, press}, kind, "page");
  const refused = replies.filter(got => got.error === REFUSED[0] && got.cause === REFUSED[1]).length;
  assert.equal(pressed, 0);
  assert.ok(refused > 0 && replies.every(got => got.ok || got.error === REFUSED[0]), JSON.stringify(replies));
  assert.ok(refused < replies.length, "beside it the click is ok");
});

chromium("a turned frame that holds only frames of its own site is clicked", async ({run, url}) => {
  const p = await attached({run, url});
  for (const into of ["page", "deeper", "open", "closed"]) {
    await p.page("nested", "rot30", into, url + "new");
    const got = await p.at(IN_FRAMED);
    assert.equal(got.ok, true, into + ": " + JSON.stringify(got));
  }
});

chromium("the box around a turned frame is not the frame: beside it the owner's click arrives", async ({run, press, url}) => {
  const p = await attached({run, url});
  await p.page("framed", "rot30");
  const corner = {x:470, y:75}; // In the frame's box, above its left edge.
  assert.deepEqual(await run(GUARD, {tab:p.tab, url:p.pin.url, point:corner}), {ok:true});
  await p.page("go", "/two");
  await press(new URL("/two", url).href, IN_FRAMED);
  assert.ok((await p.page("log")).includes("click in /two"));
  assert.deepEqual(await run(GUARD, {tab:p.tab, url:null, point:null}), {ok:true, passed:0, stopped:0, late:false});
});

chromium("the guard knows the agent's press in a pinch-zoomed page", async ({run, url}) => {
  const p = await attached({run, url});
  await run(`async tab => {
    await chrome.debugger.attach({tabId:tab}, "1.3");
    await chrome.debugger.sendCommand({tabId:tab}, "Emulation.setPageScaleFactor", {pageScaleFactor:2});
    await chrome.debugger.detach({tabId:tab});
    await chrome.scripting.executeScript({target:{tabId:tab}, func:() => { document.getElementById("same").scrollIntoView(); scrollTo(0, 0); }});
  }`, p.tab);
  const [shown] = await run(`async tab => (await chrome.scripting.executeScript({target:{tabId:tab},
    func:() => visualViewport.offsetLeft})).map(hit => hit.result)`, p.tab);
  assert.ok(shown > 2, "the page shows another part of itself: " + shown);
  const got = await p.at({x:20, y:20});
  assert.equal(got.ok, true, JSON.stringify(got));
});
