// The console read with `reload` (#11213, controls 14, 17, 18 and 20): the shipped worker over console_page.mjs. The
// checked reload itself, extension/reload_gate.js, is the network capture's and is tested in netcapture.test.mjs.
// Run: node --test crates/trusty-browser/tests/js/console_reload.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import {CANARY, ID, RELOAD, context, frame, log, main, open, request, response, thrown} from "./console_page.mjs";

const attach = (sessionId, type) => ["Target.attachedToTarget", {sessionId, targetInfo:{type}}];
const navigated = loaderId => ["Page.frameNavigated", {frame:{id:"F1", loaderId, url:"https://a.test/next"}}];
const cleared = ["Runtime.executionContextsCleared", {}];
const own = (text, more = {}) => log(text, {executionContextId:21, ...more});
const texts = r => r.console.map(e => e.text);
const ok = reply => { assert.equal(reply?.ok, true, JSON.stringify(reply)); return reply.result; };
// A read with `reload` of a page that Chrome reloads as `how` says; `events` come before it starts.
async function reload(how, {replay = [], events = [], fields = {}, ...options} = {}) {
  const all = await open(options);
  all.page.reload = how;
  all.page.replay.push(...replay);
  return {...all, reply:await all.read(events, {reload:true, ...fields})};
}
const code = source => source.split("\n").map(line => line.replace(/^\s*\/\/.*$/, "").replace(/ \/\/ .*$/, "")).join("\n");
const source = name => readFile(new URL(`../../extension/${name}`, import.meta.url), "utf8");

test("control 17: the reload's debugger commands stand in reload_gate.js only, and it holds no other", async () => {
  const read = code(await source("console_read.js")), gate = code(await source("reload_gate.js"));
  for (const name of RELOAD) assert.ok(!read.includes(name), `console_read.js names ${name}`);
  assert.ok(!/\bFetch\./.test(read) && !/tabs\.reload/.test(read), "console_read.js reloads by itself");
  const named = [...gate.matchAll(/["'`]([A-Z][A-Za-z]+\.[a-z][A-Za-z]+)["'`]/g)].map(m => m[1]);
  const events = ["Page.frameStartedNavigating", "Page.javascriptDialogOpening", "Fetch.requestPaused"];
  assert.deepEqual([...new Set(named)].sort(), [...RELOAD, ...events].sort());
  // No command is put together from parts, in either file.
  assert.equal(gate.match(/sendCommand/g).length, 1);
  for (const call of gate.matchAll(/(?<!const )\b(?:cdp|step)\(([^,)]*)/g)) assert.match(call[1], /^("[A-Za-z.]+"|method)$/);
  assert.equal(read.match(/sendCommand/g).length, 1);
  for (const name of ["netcapture.js", "pages.js"]) assert.ok(!/["'`]Page\.reload["'`]|["'`]Fetch\./.test(code(await source(name))), name);
});

test("control 17: a read without reload sends none of the reload's commands", async () => {
  const {page, read, clean} = await open();
  page.reload = {}; // The fake Chrome would carry them out.
  const r = ok(await read([log("x"), thrown("Error: e")]));
  assert.deepEqual(page.log.filter(m => RELOAD.includes(m)), []);
  assert.deepEqual([r.reloaded, r.document, page.served], [false, "doc-7", []]);
  clean("no reload");
});

test("a read with reload shows the new document from its load, and nothing of the one before", async () => {
  const old = log(CANARY, {executionContextId:1});
  const {page, clean, reply} = await reload({status:500, before:[old, request("o", `https://a.test/${CANARY}`), response("o", 500)],
    pending:[], load:[own("first inline"), thrown("Error: early", {executionContextId:21}),
      request("n", "https://a.test/api", {loaderId:"R1"}), response("n", 404)]},
  {replay:[log(CANARY, {timestamp:1}), attach("OLD", "iframe")], events:[old]});
  const r = ok(reply);
  assert.deepEqual([r.reloaded, r.document, r.stopped], [true, "doc-new", "window"]);
  assert.deepEqual(texts(r), ["first inline"]);
  assert.deepEqual(r.script_errors.map(e => e.text), ["Uncaught Error: early"]);
  assert.deepEqual(r.failed_requests.map(e => [e.url, e.status]), [["https://a.test/", 500], ["https://a.test/api", 404]]);
  assert.deepEqual(r.counts, {script_errors:1, console:1, failed_requests:2});
  assert.ok(r.console.every(e => e.before_call === false));
  assert.ok(!JSON.stringify(r).includes(CANARY), JSON.stringify(r));
  assert.deepEqual(page.served, ["GET"]);
  assert.ok(page.log.indexOf("Runtime.enable") < page.log.indexOf("Page.reload"), "Runtime was not on before the reload");
  assert.ok(page.log.indexOf("Fetch.enable") < page.log.indexOf("Page.reload"), "the reload was not checked");
  clean("a reload");
});

test("a child of the old document adds nothing after the reload", async () => {
  const {page, fire, start, pass, clean} = await open();
  page.children.S1 = [context(frame(1, "https://child.test", "F9")), log(CANARY)];
  page.children.S2 = [context(frame(1, "https://child.test", "F8")), log("new child")];
  page.replay.push(attach("S1", "iframe"));
  page.reload = {before:[], load:[own("x"), attach("S2", "iframe")]};
  const one = await start({reload:true, window_ms:3000});
  await pass(500);
  fire([context(frame(5, "https://child.test", "F9")), log(CANARY, {executionContextId:5})], "S1");
  await pass(9000, () => one.reply);
  const r = ok(one.reply);
  assert.deepEqual(texts(r).sort(), ["new child", "x"]);
  assert.deepEqual([r.counts.console, r.not_read.contexts], [2, 0]);
  assert.ok(!JSON.stringify(r).includes(CANARY));
  clean("children");
});

test("control 14: a page a submitted form made is refused and stays, and the form is not sent again", async () => {
  const {f, page, clean, reply} = await reload({method:"POST"});
  assert.deepEqual([reply.error, reply.cause, reply.tab], ["ReloadRefused", "form_result", 7], JSON.stringify(reply));
  assert.match(reply.next, /Read with reload=false.*page_navigate and read that page/);
  assert.deepEqual([page.served, f.tabs.get(7).doc], [[], "doc-7"]);
  assert.ok(page.log.includes("Fetch.failRequest"));
  clean("a form");
});

test("control 14: a page that asks first is kept, and a reload Chrome does not show is stopped", async () => {
  const asked = await reload({dialog:true});
  assert.deepEqual([asked.reply.error, asked.reply.cause, asked.page.served], ["ReloadRefused", "unsaved_input", []]);
  assert.ok(!JSON.stringify(asked.reply).includes(CANARY));
  asked.clean("a dialog");
  const quiet = await reload({quiet:true});
  assert.deepEqual([quiet.reply.error, quiet.reply.cause], ["ReloadRefused", "unconfirmed"]);
  assert.ok(quiet.page.log.includes("Page.stopLoading"));
  quiet.clean("a silent reload");
  // Without the check there is no reload.
  for (const method of ["Page.getFrameTree", "Network.setBypassServiceWorker", "Fetch.enable"]) {
    const all = await open();
    all.page.reload = {};
    all.page.fails = method;
    const reply = await all.read([], {reload:true});
    assert.deepEqual([reply.error, reply.cause, all.page.served], ["ReloadRefused", "unconfirmed", []], method);
    assert.ok(!all.page.log.includes("Page.reload"), method);
  }
});

test("control 18: a reload Chrome rejects answers a fixed token, and never its text", async () => {
  const {f, page, read, clean} = await open();
  page.reload = {quiet:true};
  page.fails = "Page.reload";
  const reply = await read([], {reload:true});
  assert.deepEqual([reply.error, reply.reason, reply.site], ["BrowserDisconnected", "worker_exception", "console.reload"], JSON.stringify(reply));
  assert.ok(!JSON.stringify([reply, f.logs]).includes(CANARY));
  clean("rejected");
});

test("control 20: only the reload's own document is read", async () => {
  // Another navigation after it: what came before is kept, and nothing of the next document.
  for (const event of [navigated("L9"), cleared]) {
    const {page, fire, start, pass, clean} = await open();
    page.reload = {load:[own("mine")]};
    const one = await start({reload:true, window_ms:30000});
    await pass(1000);
    fire([event, context({...main, id:31}), log(CANARY, {executionContextId:31}), own(CANARY)]);
    await pass(5000, () => one.reply);
    const r = ok(one.reply);
    assert.deepEqual([r.stopped, r.document, texts(r)], ["navigated", "doc-new", ["mine"]]);
    clean("moved on");
  }
  // Before the read learned which document it shows, or instead of the reload's: no entry at all.
  const away = [cleared, navigated("L9"), context({...main, id:31}), log(CANARY, {executionContextId:31})];
  for (const [name, how] of Object.entries({"at once":{load:[own(CANARY), navigated("L9")]}, "instead":{committed:away}})) {
    const {reply, clean} = await reload(how);
    assert.equal(reply.error, "DocumentChanged", `${name}: ${JSON.stringify(reply)}`);
    assert.ok(!JSON.stringify(reply).includes(CANARY) && !("result" in reply), name);
    clean(name);
  }
});

test("a flood while the page loads still names the new document", async () => {
  const {reply, clean} = await reload({load:Array(10001).fill(own("x"))});
  const r = ok(reply);
  assert.deepEqual([r.stopped, r.document, r.reloaded], ["flood", "doc-new", true]);
  clean("a flood");
});

test("a reload the server never answers ends as an error and frees the tab", async () => {
  const {reply, page, clean} = await reload({stuck:true});
  assert.deepEqual([reply.error, reply.reason, reply.site], ["BrowserDisconnected", "start_timeout", "console.reload"]);
  assert.deepEqual(page.served, ["GET"]);
  clean("no answer");
});

test("a page that moved on before the reload is not reloaded", async () => {
  const {f, page, read, clean} = await open(), attached = f.chrome.debugger.attach;
  page.reload = {};
  f.chrome.debugger.attach = async t => { await attached(t); f.tabs.get(7).doc = "doc-next"; };
  assert.equal((await read([], {reload:true})).error, "DocumentChanged");
  assert.ok(!page.log.includes("Page.reload") && !page.log.includes("Fetch.enable"));
  clean("moved on");
});

// Chrome clears the contexts of the page first and names the next document later, or here never.
const MOVES = {"a new document":[[0, navigated("L9")]], "both at once":[[0, cleared], [0, navigated("L9")]],
  "both, 5 ms apart":[[0, cleared], [5, navigated("L9")]], "both, 100 ms apart":[[0, cleared], [100, navigated("L9")]],
  "cleared contexts only":[[0, cleared]]};
test("a page that moves on while the reload's check is being set up is not reloaded", async () => {
  for (const [name, events] of Object.entries(MOVES)) for (const method of ["GET", "POST"]) for (const fails of [null, "Fetch.enable"]) {
    const why = `${name}, ${method}, ${fails}`, {f, page, fire, read, clean} = await open(), {sendCommand} = f.chrome.debugger;
    page.reload = {method};
    page.fails = fails;
    f.chrome.debugger.sendCommand = (target, command, params) => {
      if (command === "Fetch.enable") {
        f.tabs.get(7).doc = "doc-next";
        for (const [ms, event] of events) if (ms) f.ctx.setTimeout(() => fire([event]), ms); else fire([event]);
      }
      return sendCommand(target, command, params);
    };
    const reply = await read([], {reload:true});
    assert.ok(page.log.includes("Fetch.enable"), `${why}: the check was never set up`);
    assert.ok(!page.log.includes("Page.reload"), `${why}: a page the lease does not name was reloaded`);
    assert.deepEqual([reply.error, reply.document, page.served], ["DocumentChanged", "doc-next", []], `${why}: ${JSON.stringify(reply)}`);
    clean(why);
  }
});

// Chrome still ends a move to another page as Page.reload goes out, and then reloads that page.
test("a page that moves on as the reload goes out is not answered for, also when the next one was reloaded", async () => {
  const next = [context({...main, id:31}), log(CANARY, {executionContextId:31})], load = [own(CANARY)];
  for (const [name, how] of Object.entries({
    "named only":{before:[navigated("L9"), ...next], load}, "cleared and named":{before:[cleared, navigated("L9"), ...next], load},
    "named, then cleared":{before:[navigated("L9"), cleared, ...next], load}, "nothing said":{before:[navigated("L9")]},
    "after the reload was held":{pending:[navigated("L9")]}, "the server is slow":{before:[navigated("L9")], stuck:true}})) {
    const {page, reply, clean} = await reload(how, {fields:{window_ms:3000}});
    assert.deepEqual([reply.error, page.served], ["DocumentChanged", ["GET"]], `${name}: ${JSON.stringify(reply)}`);
    assert.ok(!("result" in reply) && !JSON.stringify(reply).includes(CANARY), name);
    clean(name);
  }
});

test("text of a context that was gone before the reload's own document shows is not that document's", async () => {
  const early = (id, text) => [context({...main, id}), log(text, {executionContextId:id}), thrown(`Error: ${text}`, {executionContextId:id}),
    log(CANARY, {executionContextId:99})];
  const shows = navigated("R1"), gone = [cleared, ...early(31, CANARY), cleared];
  for (const [name, status, committed, failed] of [["its contexts first", 200, [...gone, ...early(21, "mine"), shows], 0],
    ["its name first", 500, [...gone, shows, ...early(21, "mine")], 1]]) {
    const {reply, clean} = await reload({status, committed, load:[own("later")]});
    const r = ok(reply);
    assert.deepEqual([r.stopped, texts(r), r.script_errors.map(e => e.text)], ["window", ["mine", "later"], ["Uncaught Error: mine"]], name);
    assert.deepEqual([r.counts, r.not_read.contexts], [{script_errors:1, console:2, failed_requests:failed}, 1], name);
    assert.ok(!JSON.stringify(r).includes(CANARY), name);
    clean(name);
  }
});

test("a reload that is sent on to another origin shows the document it ends at", async () => {
  const {reply, clean} = await reload({origin:"https://b.test", pending:[], load:[own("landed")]});
  const r = ok(reply);
  assert.deepEqual([r.reloaded, r.document, r.stopped, texts(r)], [true, "doc-new", "window", ["landed"]]);
  clean("sent on");
});

test("the reload's own cleared contexts do not end the read, also when its document is named later", async () => {
  const {f, page, fire, start, pass, clean} = await open();
  page.reload = {committed:[cleared]};
  const one = await start({reload:true});
  await pass(200);
  assert.deepEqual([page.served, one.reply], [["GET"], null]);
  await pass(400);
  fire([["Page.frameNavigated", {frame:{id:"F1", loaderId:"R1", url:"https://a.test/"}}], context({...main, id:21}), own("mine")]);
  await pass(9000, () => one.reply);
  const r = ok(one.reply);
  assert.deepEqual([r.reloaded, r.document, r.stopped, texts(r)], [true, "doc-new", "window", ["mine"]]);
  assert.equal(f.tabs.get(7).doc, "doc-new");
  clean("named later");
});

// #14938: Chrome can name the reload's document before a look at the page finds it. The looks after the reload answer as
//   `answers` says, one by one and then as the page is; `looks` has the time of each, that of the refusal included.
async function looking(...answers) {
  const all = await open(), {f, page} = all, real = f.chrome.scripting.executeScript, looks = [];
  page.reload = {load:[own("mine")]};
  f.chrome.scripting.executeScript = async (...args) => {
    if (page.served.length === 0) return real(...args);
    looks.push(f.clock.now);
    const answer = answers[looks.length - 1];
    return answer ? answer(() => real(...args), all) : real(...args);
  };
  return {...all, looks};
}
const rejected = async () => { throw new Error("Frame with ID 0 was removed."); };
const named = doc => async look => (await look()).map(hit => ({...hit, documentId:doc}));
// Answers as `how` does, once `now()` is called.
const held = how => {
  let now;
  const until = new Promise(done => { now = done; });
  return Object.assign(async (...args) => { await until; return how(...args); }, {now});
};
const after = (ms, how) => async (look, all) => { await new Promise(done => all.f.ctx.setTimeout(done, ms)); return how(look, all); };

for (const [name, first] of [["is rejected", rejected], ["still finds the old document", named("doc-7")]]) {
  test(`a first look after the reload that ${name} is made once more after the window`, async () => {
    const {page, read, looks, clean} = await looking(first);
    const r = ok(await read([], {reload:true}));
    assert.deepEqual([r.reloaded, r.document, r.stopped, texts(r)], [true, "doc-new", "window", ["mine"]], name);
    assert.deepEqual([looks.length, looks[1] - looks[0], page.served], [2, 1000, ["GET"]], name);
    clean(name);
  });
}

test("a second look does not let through a page that moved on, has no access or stays unconfirmed", async () => {
  const leaves = async (look, {f, fire}) => {
    f.tabs.get(7).doc = "doc-next";
    fire([navigated("L9"), context({...main, id:31}), log(CANARY, {executionContextId:31})]);
    return look();
  };
  const failing = async (look, all) => { await leaves(look, all); return rejected(); };
  // The count of looks includes the one the refusal itself makes.
  for (const [name, answers, count, access, document] of [["moved on during the first look", [failing], 2, true, "doc-next"],
    ["moved on while the read waits for the first look", [after(3000, failing)], 2, true, "doc-next"],
    ["moved on during the second look", [rejected, leaves], 3, true, "doc-next"], ["no access", [rejected, rejected, rejected], 3, false, null],
    ["rejected twice", [rejected, rejected], 3, true, "doc-new"], ["the old document twice", [named("doc-7"), named("doc-7")], 3, true, "doc-new"]]) {
    const {page, read, looks, clean} = await looking(...answers);
    const reply = await read([], {reload:true});
    assert.deepEqual([reply.error, reply.access, reply.document, looks.length], ["DocumentChanged", access, document, count], `${name}: ${JSON.stringify(reply)}`);
    assert.ok(!("result" in reply) && !JSON.stringify(reply).includes(CANARY), name);
    assert.deepEqual(page.served, ["GET"], name);
    clean(name);
  }
});

test("both looks together end 5 s after the window, and a late answer starts nothing", async () => {
  const never = held(rejected), slow = held(rejected);
  for (const [name, answers, late, count] of [["the first never ends", [never], never, 2],
    ["the second never ends", [after(4000, rejected), slow], slow, 3]]) {
    const {f, page, read, looks, pass, clean} = await looking(...answers);
    const reply = await read([], {reload:true}), sent = page.log.length;
    assert.equal(reply.error, "DocumentChanged", `${name}: ${JSON.stringify(reply)}`);
    assert.deepEqual([f.clock.now - looks[0], looks.length], [1000 + 5000, count], name);
    assert.deepEqual([...f.timers.values()].filter(t => t.ms <= 5000), [], `${name}: a timer stayed`);
    late.now();
    await pass(20000);
    assert.deepEqual([looks.length, page.log.length], [count, sent], `${name}: something went out after the read`);
    clean(name);
  }
});

test("no second look goes out after a good one, or once the read was stopped or lost its debugger", async () => {
  const good = await looking();
  ok(await good.read([], {reload:true}));
  assert.equal(good.looks.length, 1);
  const ends = {...STOPS, "Chrome's own detach":({f}) => f.chrome.debugger.onDetach.fire("target_closed"),
    "our own detach":({f}) => { void f.chrome.debugger.detach({tabId:7}); }};
  for (const [name, end] of Object.entries(ends)) for (const [when, ms] of [["in the window", 500], ["while it waits for the look", 2500]]) {
    const first = held(rejected), all = await looking(first), {start, pass, looks, clean} = all, why = `${name}, ${when}`;
    const one = await start({reload:true});
    await pass(ms);
    assert.deepEqual([one.reply, looks.length], [null, 1], why);
    end(all);
    first.now(); // At once: the read still has its own commands to undo.
    await pass(20000);
    assert.notEqual(one.reply?.ok, true, why);
    assert.equal(looks.length, 1, `${why}: the page was looked at again`);
    clean(why);
  }
});

test("active header rules keep their own bypass through a reload", async () => {
  const {f, page, read} = await open();
  await f.ctx.TrustyEmulation.holdForHeaders(7);
  page.reload = {load:[own("x")]};
  assert.deepEqual(texts(ok(await read([], {reload:true}))), ["x"]);
  assert.deepEqual([page.bypass, [...page.on]], [true, ["tab Network"]]);
});

const STOPS = {
  "Cancel":({f}) => { f.chrome.runtime.onMessage.fire({type:"trusty-cancel", x:1, y:1}, {id:ID, frameId:0, tab:{id:7}}, () => {}); },
  "the end of the grant":({f, grant}) => { void f.command("grant_end", {grant, reason:"revoked", last:false}).catch(() => {}); },
  "a lost link":({f}) => { f.native.onDisconnect.fire(); },
  "an agent that left":({f, grant}) => { void f.command("page_console_stop", {grant, tab:7}).catch(() => {}); },
};
// Chrome silent from each command of the reload on; `waiting`: the server does not answer.
const PHASES = ["Page.getFrameTree", "Network.setBypassServiceWorker", "Fetch.enable", "Page.reload", "waiting"];
for (const [name, stop] of Object.entries(STOPS)) {
  test(`a reload ends within 2 s on ${name}, and sends no form then or later`, async () => {
    for (const silent of PHASES) {
      const all = await open(), {f, page, start, pass, clean} = all;
      page.reload = silent === "waiting" ? {stuck:true} : {method:"POST", quiet:silent === "Page.reload"};
      page.silent = silent;
      const one = await start({reload:true, window_ms:30000});
      await pass(200);
      assert.equal(one.reply, null, silent);
      if (silent !== "waiting") assert.equal(page.log.at(-1), silent, "the read does not wait there");
      page.mute = true;
      const from = f.clock.now;
      stop(all);
      let turn = null, refused = null;
      f.ctx.TrustyEmulation.claim(7).then(t => { turn = t; }, error => { refused = error.message; });
      await pass(20000, () => turn || refused);
      assert.equal(refused, null, `${silent}: the next command was refused`);
      await turn.release(turn.own);
      // Chrome is silent on this clock only; the margin to 2 s is for a real one that is slow.
      assert.ok(f.clock.now - from < 1200, `${silent}: ${f.clock.now - from} ms`);
      await pass(20000);
      assert.deepEqual(page.served, silent === "waiting" ? ["GET"] : [], silent);
      clean(`${name}, ${silent}`);
      if (silent === "Page.reload") {
        const [halt, unhold] = ["Page.stopLoading", "Fetch.disable"].map(m => page.log.indexOf(m));
        assert.ok(halt >= 0 && halt < unhold, `the hold ended before the load: ${page.log}`);
      }
    }
  });
}

test("a form that Chrome holds only after the stop is aborted, not let go", async () => {
  for (const [name, stop] of Object.entries(STOPS)) {
    const all = await open(), {page, fire, start, pass, clean} = all;
    page.reload = {method:"POST", quiet:true};
    await start({reload:true, window_ms:30000});
    await pass(200);
    assert.equal(page.log.at(-1), "Page.reload", name);
    stop(all);
    await pass(100);
    assert.equal(page.fetch, true, `${name}: the hold ended before the form came, so the case proves nothing`);
    fire([["Page.frameStartedNavigating", {frameId:"F1", loaderId:"R1", navigationType:"reload", url:"https://a.test/"}]]);
    page.waiting = "R1";
    fire([["Fetch.requestPaused", {requestId:"p", networkId:"R1", frameId:"F1", request:{url:"https://a.test/", method:"POST"}}]]);
    await pass(20000);
    assert.deepEqual(page.served, [], `${name}: the form was sent again: ${page.log}`);
    assert.ok(page.log.includes("Fetch.failRequest"), name);
    clean(name);
  }
});

test("our own detach during a reload stops the load first, and the read is an error", async () => {
  const {f, page, start, pass, clean} = await open();
  page.reload = {quiet:true};
  const one = await start({reload:true, window_ms:30000});
  await pass(200);
  assert.equal(page.log.at(-1), "Page.reload");
  void f.chrome.debugger.detach({tabId:7});
  await pass(3000, () => one.reply);
  assert.equal(page.log.at(-1), "Page.stopLoading");
  assert.equal(one.reply.reason, "debugger_lost", JSON.stringify(one.reply));
  assert.equal(f.chrome.debugger.detach.netcapWatched, undefined, "the watch stayed");
  clean("our own detach");
});

// Each tool's stopped run may still get Chrome's answer to its preparation while the other tool holds a form.
test("the late answer of a stopped run leaves the other tool's held form alone", async () => {
  const capture = {op:"page_capture_network", document:"doc-7", window_ms:1000, until:"window", include_bodies:false, url_filter:null,
    max_body_bytes:1000, reload:true}, read = {op:"page_console_read", document:"doc-7", window_ms:1000, max_entries:100, reload:true};
  for (const [first, second] of [[capture, read], [read, capture]]) {
    const {f, grant, other, page, pass} = await open(), {sendCommand} = f.chrome.debugger;
    page.reload = {method:"POST"};
    let answer = null;
    f.chrome.debugger.sendCommand = async (target, method, params) => {
      const got = await sendCommand(target, method, params);
      if (method === "Fetch.enable" && !answer) return new Promise(done => { answer = () => done(got); });
      if (method === "Fetch.failRequest") return new Promise(() => {}); // So the second run is judged while the answer comes.
      return got;
    };
    const {op, ...one} = first, {op:then, ...two} = second;
    void f.command(op, {grant, tab:7, ...one}).catch(() => {});
    await pass(200, () => answer);
    void f.command("grant_end", {grant, reason:"revoked", last:false}).catch(() => {});
    await pass(1000);
    const from = page.log.length;
    void f.command(then, {grant:other, tab:7, ...two}).catch(() => {});
    await pass(500, () => page.log.slice(from).includes("Fetch.enable"));
    assert.equal(page.fetch, true, `${then} holds nothing: ${page.log.slice(from)}`);
    const at = page.log.length;
    answer();
    await new Promise(done => setImmediate(done));
    assert.ok(!page.log.slice(at).includes("Fetch.disable") || page.log.slice(at).includes("Page.stopLoading"), `${op}: ${page.log.slice(at)}`);
    await pass(20000);
    assert.deepEqual(page.served, [], `${op}: the form was sent again: ${page.log.slice(from)}`);
  }
});
