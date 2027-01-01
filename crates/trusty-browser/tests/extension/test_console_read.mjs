// #11213: page_console_read in real Chromium.
// Why: only Chromium shows what it replays from before the call, whether describing a logged error runs a page's
//   getter, which contexts an extension's own script logs from, whether the banner changes the page's log, and how
//   soon a stop frees the tab while a busy page leaves the debugger's commands unanswered; and only it shows whether
//   a read with reload sends a form again, and in which order the events of the new document come.
// What: loopback pages in background tabs; each read goes through TrustyPages.commands, as the native port drives it.
// Run: node --test crates/trusty-browser/tests/extension/test_console_read.mjs
import assert from "node:assert/strict";
import test, {describe} from "node:test";
import vm from "node:vm";
import {MEASURE, measured} from "./lib/capture_stop.mjs";
import {OPEN, withChromium} from "./lib/chromium.mjs";

const PAGES = {
  // The first inline script logs before anything else; one of each kind follows.
  "/":`<!doctype html><script>console.log("first inline", {secret:"CANARY-OBJECT"});</script><p>Kinds</p><script>
    setTimeout(() => { throw new Error("thrown by a timer"); }, 0);
    Promise.reject(new Error("rejected"));
    fetch("/missing?invite=CANARY-QUERY");</script>`,
  // A logged error whose own accessors would tell the page that it is watched. Each accessor's runs and the logs of that
  //   error are counted, because the page's own console.log runs some accessors too.
  "/getter":`<!doctype html><p>Getter</p><script>
    window.ran = {logs:0, stack:0, message:0, name:0};
    const e = window.watched = new Error("watched");
    for (const key of ["stack", "message", "name"]) Object.defineProperty(e, key, {get() { window.ran[key] += 1; return "CANARY-GETTER"; }});
    const log = () => { window.ran.logs += 1; console.log(e); };
    console.log("before"); console.error(new Error("plain")); log();
    setInterval(log, 200);</script>`,
  // Page code that a logged error reaches by inheritance: only measured, see "measurement".
  "/inherited":`<!doctype html><p>Inherited</p><script>
    window.ran = {logs:0, name:0};
    class Named extends Error { get name() { window.ran.name += 1; return "Named"; } }
    const log = () => { window.ran.logs += 1; console.log(new Named("inherited")); };
    log(); setInterval(log, 200);</script>`,
  "/prepare":`<!doctype html><p>Prepare</p><script>
    window.ran = {logs:0, prepareStackTrace:0};
    Error.prepareStackTrace = error => { window.ran.prepareStackTrace += 1; return "prepared"; };
    const log = () => { window.ran.logs += 1; console.log(new Error("prepared")); };
    log(); setInterval(log, 200);</script>`,
  "/quiet":`<!doctype html><p>Quiet</p><script>console.log("only this");</script>`,
  "/watcher":`<!doctype html><p>Watcher</p><script>
    new MutationObserver(all => console.log("mutated " + all.length)).observe(document, {subtree:true, childList:true, attributes:true});
    addEventListener("resize", () => console.log("resized"));</script>`,
  "/form":`<!doctype html><p>Form</p><form id="f" method="post" action="/done"><input name="item" value="1"></form>`,
  // Each load logs its number before anything else; then one of each kind.
  "/loads":`<!doctype html><script>sessionStorage.n = 1 + Number(sessionStorage.n ?? 0); console.log("load " + sessionStorage.n);</script>
    <p>Loads</p><script>setTimeout(() => { throw new Error("late in load " + sessionStorage.n); }, 0);
    fetch("/missing?invite=CANARY-QUERY");</script>`,
  "/unsaved":`<!doctype html><p>Unsaved</p><script>addEventListener("beforeunload", e => { e.preventDefault(); e.returnValue = "x"; });</script>`,
};
const requests = []; // What the server received, of every case, as "METHOD /path".
function serve(req, res) {
  const {pathname} = new URL(req.url, "http://127.0.0.1");
  requests.push(`${req.method} ${pathname}`);
  req.resume();
  if (pathname === "/done") { res.writeHead(200, {"Content-Type":"text/html"}); res.end("<!doctype html><p>Done</p>"); return; }
  res.writeHead(PAGES[pathname] ? 200 : 404, {"Content-Type":"text/html; charset=utf-8"});
  res.end(PAGES[pathname] ?? "missing");
}

// How long a read may take to attach the debugger, in ms: it first shows the banner and waits for the tab's turn.
const HELD_WAIT = 10000;
// One read of `tab`. `held`: the debugger was attached within HELD_WAIT and before the read ended; what follows happens
//   from then on. `banner`: the page showed the agent's banner then; the mark is read in the extension's isolated world,
//   which logs nothing; the reload can take the document away under that look, which then is made again, five times at most
//   (#14942). `during` is a text the extension logs in its isolated world then, and `sent` says that the read
//   still held the debugger after it was logged. `ran`: the page's own counts after the read.
const READ = `async ({tab, window_ms = 1500, during = null, reload = false}) => {
  const look = func => chrome.scripting.executeScript({target:{tabId:tab, frameIds:[0]}, world:"MAIN", func});
  const [before] = await look(() => location.pathname);
  const ask = {id:"r", email:"qa@example.org", grant:"g", tab, op:"page_console_read", document:before.documentId,
    window_ms, max_entries:200, reload};
  const reading = __qa.command(ask).catch(error => __qa.failure(ask, error));
  let ended = false, held = false, sent = null;
  void reading.then(() => { ended = true; });
  const holds = async () => (await chrome.debugger.getTargets()).some(t => t.tabId === tab && t.attached);
  for (const limit = Date.now() + ${HELD_WAIT}; !(held = await holds()) && !ended && Date.now() < limit;) {
    await new Promise(done => setTimeout(done, 25));
  }
  const drawn = async tries => {
    try {
      return await chrome.scripting.executeScript({target:{tabId:tab, frameIds:[0]},
        func:() => { const host = globalThis.trustyOverlay?.host; return Boolean(host?.isConnected && getComputedStyle(host).display === "block"); }});
    } catch (error) {
      if (!reload || tries === 1 || error.message !== "Frame with ID 0 was removed.") throw error;
      await new Promise(done => setTimeout(done, 25));
      return drawn(tries - 1);
    }
  };
  const [mark] = await drawn(5);
  if (during) {
    await chrome.scripting.executeScript({target:{tabId:tab}, args:[during], func:text => { console.log(text); console.error(text); }});
    sent = await holds() && !ended;
  }
  const reply = await reading;
  const attached = await holds();
  const [ran] = await look(() => window.ran ?? null);
  return {before:before.documentId, after:ran.documentId, reply, attached, held, sent, banner:mark.result, ran:ran.result, version:navigator.userAgent};
}`;
const inPage = func => `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", func:${func}}))[0].result`;
const COUNTS = "() => window.ran";
// Runs each own accessor of /getter's error once and answers what the page counted meanwhile.
const TOUCH = `() => {
  const before = {...window.ran};
  for (const key of ["stack", "message", "name"]) void window.watched[key];
  return Object.fromEntries(Object.keys(before).map(key => [key, window.ran[key] - before[key]]));
}`;
// The runs of each accessor on a read page beyond what its own logs cost, by the cost per log on an equal page never read.
function added(read, unread) {
  return Object.fromEntries(Object.keys(unread).filter(key => key !== "logs")
    .map(key => [key, read[key] - read.logs * unread[key] / unread.logs]));
}
function addsNone(read, unread) {
  const both = JSON.stringify({read, unread});
  assert.ok(read.logs > 0 && unread.logs > 0, `a page logged no error, so the case proves nothing: ${both}`);
  for (const key of ["stack", "message", "name"]) {
    assert.equal(unread[key] % unread.logs, 0, `a log has no fixed cost in ${key}, so nothing can be compared: ${both}`);
  }
  assert.deepEqual(added(read, unread), {stack:0, message:0, name:0}, `the read ran an own accessor: ${both}`);
}
const texts = seen => seen.reply.result.console.map(e => e.text);
function good(t, seen) {
  t.diagnostic(JSON.stringify(seen));
  assert.equal(seen.reply.ok, true, JSON.stringify(seen.reply));
  assert.equal(seen.held, true, "the debugger was not attached during the read, so the case proves nothing");
  assert.equal(seen.attached, false, "the debugger stayed attached");
}

// No browser: /getter's own script runs in Node, with a console that reads name and message once per log, as Chrome's does.
test("the accessor check fails for one run a read adds, and for a counter that does not count", () => {
  const page = (ticks, edit = script => script) => {
    let tick;
    const describe = value => { if (value !== "before") void [value.name, value.message]; };
    const context = vm.createContext({console:{log:describe, error:describe}, setInterval:log => { tick = log; }});
    context.window = context;
    vm.runInContext(edit(/<script>([^]*)<\/script>/.exec(PAGES["/getter"])[1]), context);
    for (let i = 0; i < ticks; i++) tick();
    return {context, of:func => JSON.parse(JSON.stringify(vm.runInContext(`(${func})()`, context)))};
  };
  const unread = page(3).of(COUNTS), read = page(5);
  assert.deepEqual(unread, {logs:4, stack:0, message:4, name:4});
  addsNone(read.of(COUNTS), unread);
  for (const key of ["stack", "message", "name"]) {
    const seen = page(5);
    void seen.context.watched[key];
    assert.throws(() => addsNone(seen.of(COUNTS), unread), /the read ran an own accessor/, key);
  }
  assert.throws(() => addsNone({...unread, logs:0}, unread), /logged no error/);
  assert.deepEqual(read.of(TOUCH), {logs:0, stack:1, message:1, name:1});
  const broken = page(5, script => script.replace("window.ran[key] += 1", "window.ran[key] += 0"));
  assert.deepEqual(broken.of(TOUCH), {logs:0, stack:0, message:0, name:0});
});

// No browser: READ runs in Node over a stand-in for Chrome, whose look at the banner fails as `errors` says, one by one.
test("the banner look of a read with reload survives the replaced document, and nothing else", async () => {
  const gone = "Frame with ID 0 was removed.", refused = {id:"r", ok:false, error:"Refused"};
  const read = async (errors, ask = {reload:true}, command = async () => ({ok:true})) => {
    const seen = {looks:0, commands:0, took:0};
    const executeScript = async ({world}) => {
      if (world === "MAIN") return [{documentId:seen.commands ? "new" : "old", result:null}];
      const message = errors[seen.looks++];
      if (message) throw new Error(message);
      return [{documentId:"new", result:true}];
    };
    const context = vm.createContext({navigator:{userAgent:"stand-in"}, setTimeout:(done, ms) => { seen.took += ms; setImmediate(done); },
      chrome:{scripting:{executeScript}, debugger:{getTargets:async () => [{tabId:7, attached:true}]}},
      __qa:{command:async () => { seen.commands += 1; return command(); }, failure:() => refused}});
    return {...await vm.runInContext(`(${READ})`, context)({tab:7, ...ask}).catch(error => ({thrown:error.message})), ...seen};
  };
  const hit = await read([gone]);
  assert.deepEqual([hit.thrown, hit.banner, hit.before, hit.after, hit.looks, hit.commands], [undefined, true, "old", "new", 2, 1]);
  // An error of the extension is still the reply.
  assert.deepEqual((await read([gone], {reload:true}, async () => { throw new Error("x"); })).reply, refused);
  for (const [name, errors, ask, thrown, looks] of [["gone each time", Array(50).fill(gone), {reload:true}, gone, 5],
    ["another error", ["Cannot access contents of the page"], {reload:true}, "Cannot access contents of the page", 1],
    ["without a reload", [gone], {}, gone, 1]]) {
    const seen = await read(errors, ask);
    assert.deepEqual([seen.thrown, seen.looks, seen.commands], [thrown, looks, 1], name);
    assert.ok(seen.took <= 100, `${name}: it waited ${seen.took} ms`);
  }
});

// One limit for all browser cases, below 5 minutes; at the limit the running case's browser is stopped.
describe("in Chromium", {timeout:285000}, () => {

test("each kind is read with its count, from the first inline script on", {timeout:120000}, t =>
  withChromium(t, null, async ({run, url}) => {
    const {tab} = await run(OPEN, url), seen = await run(READ, {tab});
    good(t, seen);
    const {result} = seen.reply;
    const first = result.console.find(e => e.text === "first inline [object]");
    assert.ok(first, "the first inline script's message was not replayed");
    assert.equal(first.before_call, true);
    assert.equal(result.script_errors.length, 2);
    assert.ok(result.script_errors.some(e => e.text.includes("thrown by a timer")));
    assert.ok(result.script_errors.some(e => e.text.includes("rejected")));
    assert.deepEqual([result.counts.script_errors, result.counts.console], [2, result.console.length]);
    // Whether Chrome replays a request that failed before the read is not promised; a listed one is well formed.
    for (const e of result.failed_requests) assert.equal(new URL(e.url).pathname, "/missing");
    assert.ok(!JSON.stringify(seen.reply).includes("CANARY"));
  }, {serve}));

test("a request that fails during the read is listed once, as no script error", {timeout:120000}, t =>
  withChromium(t, null, async ({run, url}) => {
    const {tab} = await run(OPEN, url + "quiet");
    await run(`async tab => { await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN",
      func:() => { setTimeout(() => fetch("/missing?invite=CANARY-QUERY", {method:"POST", body:"CANARY-BODY"}), 1500); }}); }`, tab);
    const seen = await run(READ, {tab, window_ms:4000});
    good(t, seen);
    const {result} = seen.reply;
    assert.deepEqual(result.failed_requests, [{method:"POST", url:`${new URL(url).origin}/missing`, status:404, error:null}]);
    assert.deepEqual(result.counts, {script_errors:0, console:1, failed_requests:1});
    assert.ok(!JSON.stringify(seen.reply).includes("CANARY"));
  }, {serve}));

test("control 22, own accessors: a read adds no run to those of the page's own logs", {timeout:120000}, t =>
  withChromium(t, null, async ({run, url}) => {
    const other = await run(OPEN, url + "getter"); // The equal page, never read.
    const {tab} = await run(OPEN, url + "getter"), seen = await run(READ, {tab});
    const unread = await run(inPage(COUNTS), other.tab);
    good(t, seen);
    t.diagnostic(`own accessors: ${JSON.stringify({read:seen.ran, unread})}`);
    // Without the errors, and as errors, the read had no reason to run an accessor.
    const logged = seen.reply.result.console, label = /^\[(?:object|array|function|other|null)\]$/;
    const errors = logged.filter(e => e.text !== "before");
    assert.equal(logged.length - errors.length, 1);
    assert.ok(errors.some(e => e.level === "error" && e.before_call), "the logged plain error did not arrive");
    assert.ok(errors.some(e => e.level === "log" && e.before_call), "the stored error with accessors did not arrive");
    assert.ok(errors.some(e => e.level === "log" && !e.before_call), "no error with accessors arrived during the read");
    for (const e of errors) assert.ok(e.text && !label.test(e.text), `not described as an error: ${e.text}`);
    addsNone(seen.ran, unread);
    assert.deepEqual(await run(inPage(TOUCH), tab), {logs:0, stack:1, message:1, name:1},
      "the page does not count its accessors, so the case proves nothing");
    assert.ok(!JSON.stringify(seen.reply).includes("CANARY"));
  }, {serve}));

// Prints how often a read runs page code that a logged error inherits. It judges nothing: `read_ok` and `errors_read` say
//   whether the read described such errors at all.
test("measurement, no verdict: inherited accessors with and without a read", {timeout:120000}, t =>
  withChromium(t, null, async ({run, url}) => {
    for (const [path, what] of [["inherited", "inherited name getter"], ["prepare", "Error.prepareStackTrace"]]) {
      const other = await run(OPEN, url + path), {tab} = await run(OPEN, url + path);
      const seen = await run(READ, {tab}), without_read = await run(inPage(COUNTS), other.tab);
      t.diagnostic(`MEASURED, no verdict: ${what}: ${JSON.stringify({with_read:seen.ran, without_read,
        added_by_read:added(seen.ran, without_read), read_ok:seen.reply.ok, held:seen.held,
        errors_read:seen.reply.result?.console?.length ?? null})}`);
    }
  }, {serve}));

test("control 10: a message of the extension's own world is absent and counted", {timeout:120000}, t =>
  withChromium(t, null, async ({run, url}) => {
    const {tab} = await run(OPEN, url + "quiet"), seen = await run(READ, {tab, during:"CANARY-WORLD"});
    good(t, seen);
    assert.equal(seen.sent, true, "the message was not sent during the read, so the case proves nothing");
    assert.deepEqual(texts(seen), ["only this"]);
    assert.ok(seen.reply.result.not_read.contexts >= 1, "the isolated world logged nothing, so the case proves nothing");
    assert.ok(!JSON.stringify(seen.reply).includes("CANARY"));
  }, {serve}));

test("the banner changes nothing an ordinary page logs", {timeout:120000}, t =>
  withChromium(t, null, async ({run, url}) => {
    const {tab} = await run(OPEN, url + "quiet");
    for (let i = 0; i < 2; i++) {
      const seen = await run(READ, {tab});
      good(t, seen);
      assert.equal(seen.banner, true, "the banner did not appear, so the case proves nothing");
      assert.deepEqual(texts(seen), ["only this"]);
      assert.deepEqual(seen.reply.result.counts, {script_errors:0, console:1, failed_requests:0});
    }
    // A page that watches its own document may see the banner; what it logs is printed, not judged.
    const watcher = await run(OPEN, url + "watcher");
    const watched = await run(READ, {tab:watcher.tab});
    good(t, watched);
    assert.equal(watched.banner, true, "the banner did not appear on the watcher");
  }, {serve}));

// Controls 14 and 20.
test("a read with reload never sends a submitted form again, and the page stays", {timeout:120000}, t =>
  withChromium(t, null, async ({run, url}) => {
    const {tab} = await run(OPEN, url + "form"), posts = () => requests.filter(r => r === "POST /done").length, from = posts();
    await run(`async tab => {
      await chrome.scripting.executeScript({target:{tabId:tab}, func:() => { setTimeout(() => document.getElementById("f").requestSubmit(), 0); }});
      for (let i = 0; i < 100; i++) {
        await new Promise(done => setTimeout(done, 100));
        const [at] = await chrome.scripting.executeScript({target:{tabId:tab}, func:() => location.pathname + document.readyState}).catch(() => [{}]);
        if (at.result === "/donecomplete") return;
      }
      throw new Error("the form's result never loaded");
    }`, tab);
    assert.equal(posts() - from, 1, "the form was not sent once before the read");
    const seen = await run(READ, {tab, reload:true});
    t.diagnostic(JSON.stringify(seen));
    assert.equal(posts() - from, 1, "the reload sent the form again");
    assert.deepEqual([seen.reply.error, seen.reply.cause], ["ReloadRefused", "form_result"], JSON.stringify(seen.reply));
    assert.deepEqual([seen.after, seen.attached], [seen.before, false]);
  }, {serve}));

test("a read with reload shows the new document from its first inline script on, and nothing of the old one", {timeout:120000}, t =>
  withChromium(t, null, async ({run, url}) => {
    const {tab} = await run(OPEN, url + "loads"), from = requests.length, seen = await run(READ, {tab, reload:true});
    good(t, seen);
    const {result} = seen.reply;
    assert.deepEqual([result.reloaded, result.stopped, result.document], [true, "window", seen.after]);
    assert.notEqual(seen.after, seen.before);
    assert.deepEqual(result.console.filter(e => e.text.startsWith("load ")).map(e => [e.text, e.before_call]), [["load 2", false]]);
    assert.deepEqual(result.script_errors.map(e => /late in load \d/.exec(e.text)?.[0]), ["late in load 2"]);
    assert.deepEqual(result.failed_requests, [{method:"GET", url:`${new URL(url).origin}/missing`, status:404, error:null}]);
    assert.equal(requests.slice(from).filter(r => r === "GET /loads").length, 1);
    assert.ok(!JSON.stringify(seen.reply).includes("CANARY"));
  }, {serve}));

test("a read with reload keeps a page that asks before it is left", {timeout:120000}, t =>
  withChromium(t, null, async ({run, url}) => {
    const {tab} = await run(OPEN, url + "unsaved");
    // Chrome asks only on a page the user has touched.
    await run(`async tabId => {
      await chrome.debugger.attach({tabId}, "1.3");
      await chrome.debugger.sendCommand({tabId}, "Runtime.evaluate", {expression:"1", userGesture:true});
      await chrome.debugger.detach({tabId});
    }`, tab);
    const from = requests.length, seen = await run(READ, {tab, reload:true});
    t.diagnostic(JSON.stringify(seen));
    assert.deepEqual([seen.reply.error, seen.reply.cause], ["ReloadRefused", "unsaved_input"], JSON.stringify(seen.reply));
    assert.deepEqual([seen.after, seen.attached, requests.slice(from).includes("GET /unsaved")], [seen.before, false, false]);
  }, {serve}));

// The page's script runs without a pause, so Chrome answers none of the read's commands; the time runs from Cancel until
//   the next command holds the debugger (lib/capture_stop.mjs says which samples count).
test("Cancel ends a console read and frees the debugger within 2 s while the page answers nothing", {timeout:240000}, t =>
  withChromium(t, null, async ({run, url}) => {
    // While it records, while it starts, and while it reloads.
    for (const [at, reload] of [[null, false], ["Runtime.enable", false], ["Fetch.enable", true], ["Page.reload", true]]) {
      const sample = await measured(async () => {
        const {tab} = await run(OPEN, url + "quiet");
        const got = await run(MEASURE, {tab, stop:"cancel", busy:6000, at, withhold:null, read:true, reload});
        await run("tab => chrome.tabs.remove(tab)", tab);
        return got;
      }, text => t.diagnostic(`${at ?? "recording"}: ${text}`));
      assert.deepEqual([sample.reply.error, sample.reply.reason], ["OutcomeUnknown", "user_cancelled"], JSON.stringify(sample));
      assert.ok(sample.sent.includes("Runtime.disable"), `Runtime was not turned off: ${sample.sent}`);
    }
  }, {serve}));

});
