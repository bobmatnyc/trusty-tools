// The console read (extension/console_read.js, #11213) on the shipped worker: what enters a reply, controls 3, 5, 9
// to 13, 17 to 20 and 22. Its ends are in console_read_stop.test.mjs.
// Run: node --test crates/trusty-browser/tests/js/console_read.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {CANARY, READ, context, failure, frame, log, main, moved, open, request, response, text, thrown} from "./console_page.mjs";

const attach = (sessionId, type) => ["Target.attachedToTarget", {sessionId, targetInfo:{type}}];
const texts = list => list.map(e => e.text);
const ok = reply => { assert.equal(reply?.ok, true, JSON.stringify(reply)); return reply.result; };

test("one of each kind is listed and counted apart, with level, text and source", async () => {
  const {read, clean} = await open();
  const r = ok(await read([log(["hello", {type:"number", value:3}, {type:"object", subtype:"null", value:null}], {type:"warning"}),
    thrown("Error: broke\n    at f (https://a.test/app.js?v=1:2:3)", {url:"https://a.test/app.js?v=1#x"}),
    request("1", "https://a.test/orders/12345?invite=x", {request:{method:"POST"}}), response("1", 500), failure("1", "net::ERR_FAILED"),
    request("2", "https://b.test/gone"), failure("2", "net::ERR_NAME_NOT_RESOLVED"),
    request("3", "https://a.test/fine"), response("3", 200), request("4", "https://a.test/left"), failure("4", "net::ERR_ABORTED", {canceled:true})]));
  assert.deepEqual(r.counts, {script_errors:1, console:1, failed_requests:2});
  assert.deepEqual(r.console, [{level:"warning", text:"hello 3 null", source:{url:"https://a.test/app.js", line:5, column:9},
    stack:[{url:"https://a.test/app.js", line:5, column:9}], before_call:false}]);
  assert.deepEqual(r.script_errors, [{level:"error", text:"Uncaught Error: broke\n    at f (https://a.test/app.js:2:3)",
    source:{url:"https://a.test/app.js", line:2, column:3}, stack:[], before_call:false}]);
  assert.deepEqual(r.failed_requests, [{method:"POST", url:"https://a.test/orders/:id", status:500, error:null},
    {method:"GET", url:"https://b.test/gone", status:null, error:"name_not_resolved"}]);
  assert.deepEqual([r.document, r.stopped, r.texts_cut, r.frames_attached, r.workers_attached, r.frame_origins], ["doc-7", "window", 0, false, false, []]);
  clean("a normal end");
});

test("control 5: a logged value that is no text and no error leaves only a fixed label", async () => {
  const {read} = await open(), named = {className:CANARY, description:CANARY, preview:{description:CANARY}};
  const values = [["object", undefined, "[object]"], ["object", "array", "[array]"], ["object", "node", "[other]"], ["object", "map", "[other]"],
    ["function", undefined, "[function]"], ["symbol", undefined, "[other]"], ["object", "proxy", "[other]"]];
  const r = ok(await read(values.map(([type, subtype]) => log([{type, subtype, ...named}]))));
  assert.deepEqual(texts(r.console), values.map(v => v[2]));
  assert.ok(!JSON.stringify(r).includes(CANARY));
});

test("control 9: a message stored before the call is marked", async () => {
  const {page, read} = await open();
  page.replay = [context(main), log("old", {timestamp:page.now() - 5000}), thrown("Error: old", {}), log("now", {timestamp:page.now() + 5})];
  page.replay[2][1].timestamp = page.now() - 1;
  const r = ok(await read());
  assert.deepEqual([...r.console, ...r.script_errors].map(e => [e.text, e.before_call]),
    [["old", true], ["now", false], ["Uncaught Error: old", true]]);
});

test("control 10: only the page's own script contexts are read, and the others are counted", async () => {
  const {page, read} = await open();
  page.replay.push(context({id:2, origin:"chrome-extension://x", auxData:{isDefault:false, type:"isolated", frameId:"F1"}}), context({id:3, origin:"https://a.test"}));
  const r = ok(await read([log("mine"), log(CANARY, {executionContextId:2}), log(CANARY, {executionContextId:2}),
    log(CANARY, {executionContextId:3}), thrown(CANARY, {executionContextId:99}), log(CANARY, {executionContextId:undefined})]));
  assert.deepEqual([texts(r.console), r.counts, r.not_read.contexts], [["mine"], {script_errors:0, console:1, failed_requests:0}, 4]);
  assert.ok(!JSON.stringify(r).includes(CANARY));
});

test("control 11: a frame or worker page_read could not read adds a count and no text", async () => {
  const {page, fire, start, pass, clean} = await open();
  page.replay.push(context(frame(2, "://")), context(frame(3, "http://plain.test")), context(frame(4, "https://child.test")));
  page.children = {S1:[context(frame(1, "http://plain.test", "F9")), log(CANARY)], S2:[context(frame(1, "http://127.0.0.1:8080", "F8")), log("loop")],
    W1:[context({id:1, origin:"https://a.test/worker.js"}), log("worked")], W2:[context({id:1, origin:"data:text/javascript,1"}), log(CANARY)]};
  const one = await start();
  fire([log(CANARY, {executionContextId:2}), log(CANARY, {executionContextId:3}), log("child", {executionContextId:4}),
    request("1", `https://x.test/${CANARY}`, {frameId:"F2"}), response("1", 500), request("2", `https://x.test/${CANARY}`, {frameId:"F7"}), response("2", 500),
    attach("S1", "iframe"), attach("S2", "iframe"), attach("W1", "worker"), attach("W2", "worker"), attach("V1", "service_worker"), attach("V2", "shared_worker")]);
  await pass(5000, () => one.reply);
  const r = ok(one.reply);
  assert.deepEqual(texts(r.console).sort(), ["child", "loop", "worked"]);
  assert.equal(r.counts.console, 3);
  assert.equal(r.counts.failed_requests, 0);
  assert.deepEqual([r.not_read, r.frames_attached, r.workers_attached], [{frames:4, workers:3, contexts:0}, true, true]);
  assert.deepEqual(r.frame_origins.sort(), ["http://127.0.0.1:8080", "https://child.test"]);
  assert.ok(!JSON.stringify(r).includes(CANARY));
  clean("children");
});

test("control 12: each limit holds at its boundary and one above", async () => {
  for (const [field, good, bad] of [["window_ms", 30000, 30001], ["window_ms", 0, -1], ["max_entries", 200, 201], ["max_entries", 1, 0]]) {
    const {page, read} = await open();
    assert.equal((await read([], {[field]:good})).ok, true, `${field} ${good}`);
    const before = page.attaches;
    assert.equal((await read([], {[field]:bad})).error, "InvalidRequest", `${field} ${bad}`);
    assert.equal(page.attaches, before);
  }
  const {read} = await open(), call = {functionName:CANARY, url:"https://a.test/a.js", lineNumber:0, columnNumber:0};
  const r = ok(await read([log("x".repeat(2048)), log("x".repeat(2049)), log("x".repeat(65536)), log("x".repeat(65537)), log("é".repeat(40000)),
    log("s", {stackTrace:{callFrames:Array(20).fill(call)}}), log("s", {stackTrace:{callFrames:Array(21).fill(call)}})]));
  assert.deepEqual(r.console.map(e => [e.text?.length ?? null, e.stack.length]), [[2048, 1], [2048, 1], [2048, 1], [null, 1], [null, 1], [1, 20], [1, 20]]);
  assert.equal(r.texts_cut, 2);
  assert.ok(!JSON.stringify(r).includes(CANARY), "a function name");
});

test("control 12: entries, reply bytes and the buffer are bounded, and errors go before console messages", async () => {
  const {read} = await open();
  const noise = Array.from({length:300}, (_, i) => log(`n${i}`));
  let r = ok(await read([...noise, thrown("Error: last"), request("1", "https://a.test/x"), response("1", 404)], {max_entries:200}));
  assert.deepEqual([r.script_errors.length, r.failed_requests.length, r.console.length], [1, 1, 198]);
  assert.deepEqual(r.counts, {script_errors:1, console:300, failed_requests:1});
  r = ok(await (await open()).read([...Array(150).fill(log("y ".repeat(1024))), thrown("Error: last")], {max_entries:200}));
  assert.ok(Buffer.byteLength(JSON.stringify([r.console, r.script_errors, r.failed_requests])) <= 64 * 1024 + 100);
  assert.ok(r.console.length > 20 && r.console.length < 40, `${r.console.length}`);
  assert.deepEqual([r.script_errors.length, r.counts.console], [1, 150]);
});

test("control 13: a flooding page is stopped after 10,000 events", async () => {
  for (const [n, stopped] of [[9999, "window"], [10000, "flood"]]) { // One more is the page's context.
    const {f, start, fire, pass, clean} = await open(), one = await start({window_ms:30000}), from = f.clock.now;
    fire(Array(n).fill(log("x")));
    await pass(40000, () => one.reply);
    const r = ok(one.reply);
    assert.deepEqual([r.stopped, r.counts.console], [stopped, 9999]);
    assert.equal(f.clock.now - from >= 30000, stopped === "window");
    clean(stopped);
  }
});

test("control 17: a setting that is not data is refused before any attach", async () => {
  const {page, read} = await open();
  for (const more of [{script:"1"}, {expression:"1"}, {reload:"true"}, {reload:1}, {reload:null}, {window_ms:"1"}, {max_entries:null}]) {
    assert.equal((await read([], more)).error, "InvalidRequest", JSON.stringify(more));
  }
  assert.equal(page.attaches, 0);
});

test("control 18: a refusal carries fixed tokens and never Chrome's text", async () => {
  for (const [spoil, want] of [[p => { p.busy = `Cannot attach to ${CANARY}`; }, "DebuggerBusy"],
    [p => { p.fails = "Runtime.enable"; }, "BrowserDisconnected"]]) {
    const {f, page, read} = await open();
    spoil(page);
    const reply = await read();
    assert.equal(reply.error, want);
    assert.ok(!JSON.stringify([reply, f.logs]).includes(CANARY), JSON.stringify(reply));
    assert.equal(page.attached, false);
    if (want === "BrowserDisconnected") assert.deepEqual([reply.reason, reply.site, reply.exception], ["worker_exception", "console.enable", "error"]);
  }
});

test("control 19: no header, body or status text is kept, and an error is one of a fixed list", async () => {
  const seen = [], patch = (file, source) => file === "console_read.js"
    ? source.replace("resolve();\n      const counts", "globalThis.__kept([...places].map(p => p.held), [...requests.values()].map(({one, ...r}) => r)); resolve();\n      const counts") : source;
  const {f, read} = await open({patch});
  f.ctx.__kept = (...all) => seen.push(JSON.stringify(all));
  const secret = {headers:{Cookie:CANARY, "X-A":CANARY}, postData:CANARY, statusText:CANARY, mimeType:CANARY};
  const errors = [["net::ERR_CONNECTION_REFUSED", {}, "connection_refused"], [`net::ERR_${CANARY}`, {}, "other"], ["net::ERR_CERT_DATE_INVALID", {}, "certificate"],
    ["net::ERR_FAILED", {corsErrorStatus:{corsError:CANARY}}, "cors"], ["net::ERR_FAILED", {blockedReason:CANARY}, "blocked"], [`toString ${CANARY}`, {}, "other"]];
  const r = ok(await read([request("1", "https://a.test/a", {request:{...secret, method:CANARY}, initiator:{url:CANARY}}), response("1", 500, secret),
    request("9", "https://a.test/open", {request:secret}),
    ...errors.flatMap(([e, more], i) => [request(`e${i}`, "https://a.test/b", {request:secret}), failure(`e${i}`, e, more)])]));
  assert.equal(seen.length, 1);
  assert.ok(!seen[0].includes(CANARY) && !JSON.stringify(r).includes(CANARY), seen[0]);
  assert.deepEqual(r.failed_requests.map(e => e.error ?? e.method), ["OTHER", ...errors.map(e => e[2])]);
});

test("control 20: a navigation ends the read, and nothing of the next document enters", async () => {
  for (const event of [["Page.frameNavigated", {frame:{id:"F1", loaderId:"L2", url:"https://a.test/next"}}], ["Runtime.executionContextsCleared", {}]]) {
    const {f, read, clean} = await open(), from = f.clock.now;
    const r = ok(await read([["Page.frameNavigated", {frame:{id:"F5", parentId:"F1"}}], log("before"), event,
      context({...main, id:5}), log(CANARY, {executionContextId:5}), log(CANARY)], {window_ms:30000}));
    assert.deepEqual([r.stopped, texts(r.console), r.counts.console], ["navigated", ["before"], 1]);
    assert.ok(f.clock.now - from < 30000);
    clean("navigated");
  }
  // One that came while the read waited for its turn.
  const {f, page, read, clean} = await open(), attached = f.chrome.debugger.attach;
  f.chrome.debugger.attach = async t => { await attached(t); f.tabs.get(7).doc = "doc-next"; };
  page.replay.push(log(CANARY));
  const reply = await read();
  assert.deepEqual([reply.error, reply.document], ["DocumentChanged", "doc-next"]);
  clean("moved on");
});

test("control 22: a Chrome older than 138 is refused by name before any attach", async () => {
  for (const version of [137, "x"]) {
    const {page, read} = await open({version}), reply = await read();
    assert.equal(reply.error, "BrowserTooOld");
    assert.match(reply.next, /138/);
    assert.equal(page.attaches, 0);
  }
  assert.equal((await (await open({version:138})).read()).ok, true);
});

test("a document that is not the lease's is refused, and active headers are hidden", async () => {
  const {f, page, read} = await open();
  for (const document of ["doc-other", null]) assert.equal((await read([], {document})).error, "DocumentChanged");
  assert.equal(page.attaches, 0);
  f.ctx.TrustyHeaderMasks.add("t", [`${CANARY} one two`]);
  const r = ok(await read([log(`sent ${CANARY} one two`), log(["a", text(`${CANARY} one`), "two"])]));
  assert.deepEqual(texts(r.console), ["sent [REDACTED]", "a [REDACTED]"]);
  assert.equal(READ.document, "doc-7");
});

// #11213 S2: a request belongs to the document whose loader made it. F2 shows a readable document until it moves to one
// page_read could not read, which may have no script context (a CSP sandbox).
test("control 11: a request is judged by the document that made it, in every order of events, or not at all", async () => {
  const secret = [request("9", `http://intranet.test/${CANARY}`, {frameId:"F2", loaderId:"L2"}), response("9", 500)];
  const gone = ["Runtime.executionContextDestroyed", {executionContextId:2}], refused = context(frame(12, "http://intranet.test", "F2"));
  const load = request("L2", "http://intranet.test/", {frameId:"F2", loaderId:"L2", type:"Document"});
  const blank = context(frame(13, "https://child.test", "F2")); // about:blank, which the parent can reach while L2 loads.
  const orders = {"navigated, then the request":[moved("F2", "L2"), ...secret], "the request, then navigated":[...secret, moved("F2", "L2")],
    "a context, then the request":[moved("F2", "L2"), refused, ...secret], "the request, then a context":[...secret, moved("F2", "L2"), refused],
    "the context goes":[gone, ...secret], "the request, then the context goes":[...secret, gone], "another context at once":[...secret, refused],
    "the document request first":[load, ...secret], "a blank document while it loads":[load, blank, ...secret, moved("F2", "L2")]};
  for (const [name, events] of Object.entries(orders)) {
    const {page, read, clean} = await open();
    page.replay.push(context(frame(2, "https://child.test")));
    const r = ok(await read([...events, request("1", "https://a.test/own"), response("1", 404)]));
    assert.ok(!JSON.stringify(r).includes(CANARY), `${name}: ${JSON.stringify(r.failed_requests)}`);
    assert.deepEqual([r.failed_requests.map(e => e.url), r.counts.failed_requests], [["https://a.test/own"], 1], name);
    assert.ok(r.not_read.frames >= 1, name);
    clean(name);
  }
  // What a readable document did before the move, and what the next readable one does, is read.
  const {page, read} = await open();
  page.replay.push(context(frame(2, "https://child.test")));
  const r = ok(await read([request("1", "https://child.test/one", {frameId:"F2"}), response("1", 500), gone, moved("F2", "L2"),
    context(frame(5, "https://next.test", "F2")), request("2", "https://next.test/two", {frameId:"F2", loaderId:"L2"}), response("2", 500)]));
  assert.deepEqual([r.failed_requests.map(e => e.url), r.not_read.frames], [["https://child.test/one", "https://next.test/two"], 0]);
});

test("control 11: a frame of another process keeps its requests, until it moves on too", async () => {
  const {page, fire, start, pass, clean} = await open(), at = (id, loader) => request(id, `https://child.test/${id}`, {frameId:"F2", loaderId:loader});
  page.children.S1 = [context(frame(1, "https://child.test", "F2"))];
  const one = await start();
  // The tab's own session names the document that then runs in S1.
  fire([request("L2", "https://child.test/", {frameId:"F2", loaderId:"L2", type:"Document"}), attach("S1", "iframe")]);
  await pass(10);
  fire([at("one", "L2"), response("one", 500), moved("F2", "L3"), at("two", "L3"), response("two", 500)], "S1");
  await pass(5000, () => one.reply);
  const r = ok(one.reply);
  assert.deepEqual([r.failed_requests.map(e => e.url), r.not_read.frames], [["https://child.test/one"], 1]);
  clean("another process");
});

// Chromium names no loader for the main script of a worker, which it reports with the frame that made the worker.
const unnamed = (id, url, more = {}) => request(id, url, {loaderId:"", type:"Script", ...more});

test("a worker that starts during the read leaves the page's failed requests in the reply", async () => {
  const own = [request("1", "https://a.test/own"), response("1", 404)], after = [request("2", "https://a.test/late"), response("2", 500)];
  for (const loaderId of ["", undefined]) {
    const {page, read, clean} = await open();
    page.replay.push(context(frame(2, "https://child.test")));
    const child = [request("3", "https://child.test/in", {frameId:"F2"}), unnamed("w2", "https://child.test/w.js", {frameId:"F2", loaderId}), response("3", 500)];
    const r = ok(await read([...own, unnamed("w", "https://a.test/worker.js", {loaderId}), response("w", 200), attach("W1", "worker"), ...child, ...after]));
    assert.deepEqual([r.failed_requests.map(e => e.url), r.counts.failed_requests, r.not_read.frames],
      [["https://a.test/own", "https://child.test/in", "https://a.test/late"], 3, 0], String(loaderId));
    clean("a worker");
  }
});

test("control 11: a request without a loader is given to no frame", async () => {
  for (const loaderId of ["", undefined]) {
    const {page, read} = await open();
    page.replay.push(context(frame(4, "https://child.test")), context(frame(5, "http://intranet.test")));
    const r = ok(await read([unnamed("4", "https://child.test/w.js", {frameId:"F4", loaderId}), unnamed("5", `http://intranet.test/${CANARY}`, {frameId:"F5", loaderId}),
      response("4", 500), response("5", 500)]));
    assert.deepEqual([r.failed_requests, r.counts.failed_requests], [[], 0], String(loaderId));
    assert.ok(r.not_read.frames >= 1);
    // Nor to the document of a navigation that names no loader.
    const two = await open();
    two.page.replay.push(context(frame(4, "https://child.test")));
    const s = ok(await two.read([moved("F4", loaderId), context(frame(6, "https://child.test", "F4")),
      unnamed("5", `http://intranet.test/${CANARY}`, {frameId:"F5", loaderId}), response("5", 500)]));
    assert.deepEqual(s.failed_requests, [], String(loaderId));
  }
});

test("control 11: no request of the next page is listed, however the read learns of it", async () => {
  const own = [request("1", "https://a.test/own"), response("1", 404)];
  const next = [request("9", `https://a.test/${CANARY}`, {loaderId:"L2"}), response("9", 500)];
  const named = ["Page.frameNavigated", {frame:{id:"F1", loaderId:"L2", url:"https://a.test/next"}}], cleared = ["Runtime.executionContextsCleared", {}];
  const load = request("L2", "https://a.test/next", {loaderId:"L2", type:"Document"});
  for (const [name, events, want] of [["named", [...own, ...next, named], ["https://a.test/own"]], ["cleared, then named", [...own, ...next, cleared, named], ["https://a.test/own"]],
    ["only the next page's", [...next, named], []], ["only the next page's, cleared first", [...next, cleared, named], []],
    ["cleared and never named", [...next, cleared], []], ["the document request seen", [...own, load, ...next], ["https://a.test/own"]]]) {
    const {read, clean} = await open(), r = ok(await read(events));
    assert.deepEqual([r.failed_requests.map(e => e.url), r.counts.failed_requests], [want, want.length], name);
    clean(name);
  }
});
