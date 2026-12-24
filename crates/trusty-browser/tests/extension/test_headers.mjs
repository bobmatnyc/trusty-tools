// Extra request headers for one tab and one origin (#14102): the rules, every removal, the tab's queue, the time
// bound, the service-worker bypass and the silence about values. The shipped worker runs on a fake Chrome
// (lib/headers_worker.mjs). `without` takes one guard out and expects the check to fail.
// Run: node --test crates/trusty-browser/tests/extension/test_headers.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {NAME, ORIGIN, VALUE, connected, gate, plain, settle, worker} from "./lib/headers_worker.mjs";

const LEFTOVER = [{id:4, action:{}, condition:{tabIds:[7]}}, {id:9, action:{}, condition:{tabIds:[3]}}];
const ACTIVE = {active:1};
// Runs `check` on the shipped source, then with `from` replaced, where it must fail an assertion.
async function guarded(check, file, from, to) {
  await check({});
  let hit = 0;
  const patch = (name, text) => {
    if (name !== file) return text;
    hit += text.split(from).length - 1;
    return text.replaceAll(from, to);
  };
  await assert.rejects(check({patch}), {name:"AssertionError"}, `the check passes without: ${from}`);
  assert.ok(hit > 0, `not in ${file}: ${from}`);
}

test("a set installs the two rules the spike proved, for one tab and one origin", async () => {
  const w = await connected();
  const headers = [{name:NAME, value:VALUE}, {name:"X-Two", value:"2"}];
  const reply = await w.set(7, headers);
  assert.deepEqual([reply.ok, reply.tab, reply.result], [true, 7, {active:2}]);
  const requestHeaders = headers.map(h => ({header:h.name, operation:"set", value:h.value}));
  const [load, rest] = w.rules;
  assert.deepEqual(load, {id:load.id, action:{type:"modifyHeaders", requestHeaders}, condition:{tabIds:[7],
    regexFilter:"^https:\\/\\/app\\.example\\.test\\/", resourceTypes:["main_frame"]}});
  assert.deepEqual(rest.condition, {...load.condition, topDomains:["app.example.test"],
    initiatorDomains:["app.example.test"], resourceTypes:["sub_frame", "stylesheet", "script", "image", "font",
      "object", "xmlhttprequest", "ping", "csp_report", "media", "websocket", "webtransport", "webbundle", "other"]});
  // Another tab has its own rules; a second set replaces the first tab's only.
  assert.equal((await w.set(8, undefined, "http://localhost:8123")).ok, true);
  assert.equal(w.ofTab(8)[0].condition.regexFilter, "^http:\\/\\/localhost:8123\\/");
  assert.deepEqual((await w.set(7, [{name:"X-New", value:"n"}])).result, ACTIVE);
  assert.deepEqual([w.rules.length, w.ofTab(7)[0].action.requestHeaders[0].header], [4, "X-New"]);
  assert.equal(new Set(w.rules.map(r => r.id)).size, 4);
});

test("a frame outside the contract is refused and installs nothing", async () => {
  const w = await connected();
  const h = [{name:NAME, value:VALUE}];
  for (const [headers, origin] of [[h, ORIGIN + "/"], [h, "http://app.example.test"], [h, "https://*.example.test"], [h, null],
    [[], ORIGIN], [[...h, {name:NAME.toLowerCase(), value:"x"}], ORIGIN], [[{name:"a b", value:"x"}], ORIGIN],
    [[{name:"A", value:"x\ny"}], ORIGIN], [[{name:"A", value:""}], ORIGIN], [Array(5).fill(h[0]), ORIGIN]]) {
    assert.equal((await w.set(7, headers, origin)).error, "InvalidRequest", JSON.stringify([headers, origin]));
  }
  assert.equal((await w.set(99)).error, "TabNotFound");
  assert.equal((await w.set(7, undefined, undefined, {grant:"g-none"})).error, "UnknownGrant");
  w.hosts = false;
  assert.equal((await w.set()).error, "PermissionNeeded");
  assert.deepEqual([w.rules, w.attached.size], [[], 0]);
});

test("a Chrome without topDomains is refused, and a clear is still accepted", async () => {
  for (const options of [{userAgent:"Mozilla/5.0 Chrome/144.0.0.0"}, {userAgent:"none"}, {api:false}]) {
    const w = await connected(options);
    assert.equal((await w.set()).error, "HeadersUnsupported");
    assert.deepEqual([(await w.clear()).result, w.rules], [{active:0}, []]);
  }
});

// Every end removes the tab's rules and frees its debugger; each has its own guard.
const NO = "void 0";
for (const [name, act, file, from, to = NO] of [
  ["a clear", async w => { assert.deepEqual((await w.clear()).result, {active:0}); }, "headers.js",
    "      await strip(tab); // #14102 F4", "      // F4"],
  ["a closed tab", w => w.chrome.tabs.onRemoved.fire(7), "worker.js", "void TrustyHeaders.closed(tab)"],
  ["the grant's end", async w => { assert.equal((await w.end()).ok, true); }, "pages.js", "headers?.ended(req.grant)"],
  ["a lost native port", w => w.drop(), "worker.js", "void TrustyHeaders.lost()"],
  ["a sign-in change", w => w.chrome.identity.onSignInChanged.fire(), "worker.js", "void TrustyHeaders.lost()"],
  ["a detached debugger", w => { w.attached.delete(7); return w.chrome.debugger.onDetach.fire({tabId:7}, "canceled_by_user"); },
    "emulation.js", "globalThis.TrustyHeaders?.detached(source.tabId)"]]) {
  test(`${name} removes the tab's rules and lets the debugger go`, () => guarded(async options => {
    const w = await connected(options);
    assert.deepEqual((await w.set()).result, ACTIVE);
    assert.equal(w.ofTab(7).length, 2);
    await act(w);
    assert.ok(await w.until(() => w.ofTab(7).length === 0 && !w.attached.has(7)), `rules left after ${name}`);
  }, file, from, to));
}

test("the end of one grant or tab leaves the others", async () => {
  const w = await connected();
  await w.set(7);
  await w.set(8, undefined, undefined, {grant:"g-2"});
  await w.end("g-1");
  await w.chrome.tabs.onRemoved.fire(3);
  assert.deepEqual([w.ofTab(7).length, w.ofTab(8).length, w.attached.has(8)], [0, 2, true]);
});

test("a clear needs no grant row", async () => {
  const w = await connected();
  await w.set();
  delete w.session.grants["g-1"];
  assert.deepEqual((await w.clear()).result, {active:0});
  assert.deepEqual(w.rules, []);
});

test("leftover rules go first at a worker start, before the port opens", () => guarded(async options => {
  const w = await worker({rules:LEFTOVER, ...options});
  assert.ok(await w.until(() => w.order.includes("connect")), "never connected");
  assert.deepEqual([w.rules, w.order.slice(0, 4)], [[], ["list", "remove", "list", "connect"]]);
}, "worker.js", "TrustyHeaders.ready()", "Promise.resolve()"));

test("a failed start cleanup keeps the port closed until a later one works", async () => {
  const w = await worker({rules:LEFTOVER, failSweep:1});
  assert.ok(await w.until(() => w.order.includes("connect")), "never connected");
  assert.deepEqual([w.rules, w.order.indexOf("remove") < w.order.indexOf("connect")], [[], true]);
  assert.ok(!JSON.stringify([w.stored, w.logs]).includes("CANARY"));
});

test("a removal that fails is tried again until the rules are gone", async () => {
  const w = await connected();
  await w.set();
  w.fail.remove = 2;
  await w.drop();
  assert.ok(await w.until(() => w.rules.length === 0), "the rules stayed");
});

// F3, D1. `when` stalls the step a set waits on; the end arrives meanwhile.
const ends = {
  port:w => w.drop(), grant:w => { void w.end(); return settle(); },
  tab:w => { w.tabs.delete(7); return w.chrome.tabs.onRemoved.fire(7); },
};
for (const [what, end] of Object.entries(ends)) {
  test(`a set whose ${what} ended before the install adds nothing`, async () => {
    const w = await connected(), wait = gate();
    w.stall.list = wait.wait; // The last wait before the final check.
    const reply = w.set();
    await settle();
    void end(w);
    await settle();
    wait.open();
    const answer = await reply;
    assert.ok(what === "port" ? answer === null : ["UnknownGrant", "TabNotFound"].includes(answer.error), JSON.stringify(answer));
    assert.ok(await w.until(() => w.attached.size === 0), "the debugger stayed attached");
    assert.deepEqual([w.rules, w.order.includes("install")], [[], false]);
  });
  test(`a ${what} that ends during the install leaves no rule`, async () => {
    const w = await connected(), wait = gate();
    w.stall.install = wait.wait;
    const reply = w.set();
    assert.ok(await w.until(() => w.order.includes("install")), "no install");
    void end(w);
    await settle();
    assert.equal(w.order.filter(s => s === "remove").length, 0, "the removal waits for the install");
    wait.open();
    await reply;
    assert.ok(await w.until(() => w.rules.length === 0 && w.attached.size === 0), "a late install left its rules");
    assert.equal(w.overlap, 1);
  });
}
test("the port check right before the install is needed", () => guarded(async options => {
  // The port ends with no other signal than the check itself.
  const w = await connected(options), wait = gate();
  w.ctx.TrustyHeaders.lost = async () => {};
  w.stall.list = wait.wait; // The last wait before the final check.
  void w.set();
  await settle();
  await w.drop();
  wait.open();
  await w.pass(9000);
  assert.ok(!w.order.includes("install"), "installed after the port closed");
}, "headers.js", "job.dead || !deps.live()", "false"));

test("the check after the install is needed", () => guarded(async options => {
  // The row goes while Chrome installs; no grant_end reaches this worker.
  const w = await connected(options), wait = gate();
  w.stall.install = wait.wait;
  const reply = w.set();
  assert.ok(await w.until(() => w.order.includes("install")), "no install");
  delete w.session.grants["g-1"];
  wait.open();
  assert.equal((await reply)?.error, "UnknownGrant");
  assert.deepEqual(w.rules, []);
}, "headers.js", "      await stands();\n      mark.live", "      mark.live"));

test("sets, clears and removals of one tab never overlap and keep their order", () => guarded(async options => {
  const w = await connected(options), wait = gate();
  w.stall.install = wait.wait;
  const set = w.set(), clear = w.clear();
  assert.ok(await w.until(() => w.order.includes("install")), "no install");
  void w.chrome.debugger.onDetach.fire({tabId:3});
  await settle();
  wait.open();
  assert.deepEqual([(await set).result, (await clear).result], [ACTIVE, {active:0}]);
  await settle();
  assert.deepEqual([w.rules, w.overlap], [[], 1], "the clear applies after the set");
}, "headers.js", "(tails.get(tab) ?? Promise.resolve()).then(task)", "Promise.resolve().then(task)"));

test("a failed install leaves no rule, older ones included", async () => {
  const w = await connected();
  await w.set();
  w.fail.install = 1;
  const reply = await w.set(7, [{name:"X-New", value:"n"}]);
  assert.deepEqual([reply.error, w.rules], ["HeadersFailed", []]);
  assert.ok(await w.until(() => w.attached.size === 0), "attached");
});

// D2: `send` answers null once the broker's 8 s have passed.
async function answered(reply, error) {
  const answer = await reply;
  assert.ok(answer !== null, "no answer inside 8 s");
  assert.equal(answer.error, error);
}
test("a busy debugger answers DebuggerBusy and installs nothing", async () => {
  const w = await connected();
  // An act of ours whose turn never ends.
  await w.ctx.TrustyEmulation.claim(8);
  await answered(w.set(8), "DebuggerBusy");
  assert.deepEqual([w.rules, w.order.includes("install")], [[], false]);
});

test("a page that never answers the bypass is DebuggerBusy inside 8 s", async () => {
  const w = await connected();
  w.stall["Network.enable"] = new Promise(() => {});
  await answered(w.set(), "DebuggerBusy");
  assert.deepEqual(w.rules, []);
  assert.ok(await w.until(() => w.attached.size === 0), "attached");
});

test("a step Chrome never answers is refused inside 8 s and a late install is undone", () => guarded(async options => {
  for (const [name, error] of [["identity", "DebuggerBusy"], ["list", "DebuggerBusy"], ["install", "HeadersFailed"]]) {
    const w = await connected(options), wait = gate();
    w.stall[name] = wait.wait;
    await answered(w.set(), error);
    wait.open();
    delete w.stall[name];
    assert.ok(await w.until(() => w.rules.length === 0 && w.attached.size === 0), `a late ${name} left rules`);
    assert.deepEqual((await w.set()).result, ACTIVE, "the queue moves on");
  }
}, "headers.js", "ANSWER_MS = 7000", "ANSWER_MS = 700000"));

test("a clear that Chrome refuses or never answers is a fixed code", async () => {
  const w = await connected();
  await w.set();
  w.fail.remove = 1;
  await answered(w.clear(), "HeadersFailed");
  w.stall.remove = new Promise(() => {});
  await answered(w.clear(), "HeadersFailed");
});

// R1, R7: the check before a port opens does not wait for the tab's queue.
test("a rule change Chrome applied and never answered is gone before the port opens again", () => guarded(async options => {
  const w = await connected(options);
  w.landed = new Promise(() => {});
  w.fail.remove = Infinity; // Chrome also refuses every removal until the port is lost.
  await answered(w.set(), "HeadersFailed");
  await answered(w.clear(), "HeadersFailed");
  assert.equal(w.ofTab(7).length, 2);
  await w.drop();
  w.fail.remove = 2; // The queue's removals fail for longer than the port takes to open.
  assert.ok(await w.again(), "never connected again");
  assert.deepEqual([w.standing, w.rules], [[0, 0], []]);
  w.landed = null;
  assert.deepEqual((await w.set(8)).result, ACTIVE, "other tabs go on");
}, "headers.js", "      swept = null; // The next", "      // The next"));

test("removals that keep failing keep the port closed", () => guarded(async options => {
  const w = await connected(options);
  await w.set();
  w.fail.remove = Infinity;
  await w.drop();
  await w.pass(60000);
  assert.deepEqual([w.standing, w.rules.length], [[0], 2], "a port opened over standing rules");
  w.fail.remove = 0;
  await w.pass(31000); // The longest wait between two connects is 30 s.
  assert.deepEqual([w.standing, w.rules], [[0, 0], []]);
}, "headers.js", "      swept = null; // The next", "      // The next"));

test("a start cleanup that outlives its bound spares a newer set", () => guarded(async options => {
  const slow = gate(), w = await worker({rules:LEFTOVER, slow:slow.wait, ...options});
  await w.pass(7000);
  assert.deepEqual(w.standing, [], "connected before the check");
  delete w.stall.list;
  assert.ok(await w.again(), "never connected");
  assert.deepEqual((await w.set()).result, ACTIVE);
  slow.open();
  await settle();
  assert.equal(w.ofTab(7).length, 2, "the late cleanup removed the newer set");
}, "headers.js", "if (run.over) throw unswept();", ""));

test("a pending set's rule ids are not given to a newer set", () => guarded(async options => {
  const w = await connected(options), wait = gate();
  w.stall.install = wait.wait;
  await answered(w.set(), "HeadersFailed");
  await w.drop();
  delete w.stall.install;
  assert.ok(await w.again(), "never connected again");
  assert.deepEqual((await w.set(8)).result, ACTIVE);
  wait.open();
  await settle();
  assert.deepEqual([w.ofTab(7).length, w.ofTab(8).length], [0, 2], "the late set or its removal hit the newer one");
}, "headers.js", "Math.max(nextRule, ", "Math.max(1, "));

// The bypass, as Chrome keeps it: Network.disable and a detach end it.
const held = w => w.attached.get(7)?.bypass === true;
const EMULATE = {tab:7, javascript:true, color_scheme:"dark", width:0, height:0};
const PLAIN = {...EMULATE, color_scheme:null};
const CAPTURE = {tab:7, document:"D1", window_ms:30, until:"window", include_bodies:true, url_filter:"/v1/",
  max_body_bytes:2097152, reload:false};
for (const [what, file, from, to] of [
  ["a capture's Network.disable", "netcapture.js", "if (!deps.headers(tabId)) await quiet", "await quiet"],
  ["an emulation reset's detach", "emulation.js", "entry.headers || entry.emulating) return;", "entry.emulating) return;"]]) {
  test(`the service-worker bypass and the attachment outlive ${what}`, () => guarded(async options => {
    // The re-arm after the capture would hide the first guard, so that case takes both out.
    const patch = options.patch && ((name, text) => options.patch(name, text)
      .replace(what.startsWith("a capture") ? "await quiet(deps.bypass(tabId));" : "\u0000", ""));
    const w = await connected({...options, ...(patch ? {patch} : {})});
    await w.set();
    assert.ok(held(w), "no bypass after the set");
    assert.equal((await w.send("page_emulate", EMULATE)).ok, true);
    assert.equal((await w.send("page_capture_network", CAPTURE)).ok, true);
    assert.ok(held(w), "lost after the capture");
    assert.equal((await w.send("page_emulate", PLAIN)).ok, true);
    assert.ok(held(w), "lost after the emulation reset");
    assert.deepEqual([w.order.filter(s => s === "detach").length, w.ofTab(7).length], [0, 2]);
    await w.clear();
    assert.ok(await w.until(() => w.attached.size === 0), "attached after the clear");
  }, file, from, to));
}

test("headers that end leave a running emulation or capture its attachment", async () => {
  const w = await connected();
  await w.send("page_emulate", EMULATE);
  await w.set();
  await w.clear();
  await settle();
  assert.deepEqual([w.attached.has(7), held(w)], [true, false]);
  await w.send("page_emulate", PLAIN);
  assert.equal(w.attached.size, 0);
  // A capture that shares the headers' attachment finishes after a clear.
  await w.set();
  const capture = w.send("page_capture_network", {...CAPTURE, window_ms:3000});
  await w.pass(40);
  assert.deepEqual((await w.clear()).result, {active:0});
  assert.ok(w.attached.has(7));
  assert.equal((await capture).ok, true, "the capture lost its debugger");
  assert.ok(await w.until(() => w.attached.size === 0), "attached");
});

test("no name, value or Chrome text reaches a reply, a log or storage", () => guarded(async options => {
  const w = await connected(options), replies = [];
  for (const step of ["list", "install", "remove"]) {
    w.fail[step] = 1;
    replies.push(await w.set());
    replies.push(await w.clear());
  }
  replies.push(await w.set(), await w.end(), await w.set());
  await w.drop();
  await settle();
  const seen = JSON.stringify([replies, w.logs, w.stored, plain(w.session)]);
  for (const text of ["CANARY", NAME, "Chrome says", "secret.example"]) assert.ok(!seen.includes(text), `${text} in ${seen}`);
  assert.ok(replies.some(r => r.error === "HeadersFailed"));
}, "headers.js", 'throw error?.fields ? error : refuse("HeadersFailed", {tab})', "throw refuse(error.message)"));
