// #13300 P2: the Architect side panel. The worker runs in the shared fixture (fake Chrome and native port); the
//   popup and the panel page run in a vm against a minimal fake DOM.
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {ENROLLED, codeFixture, plain, settle} from "./fixture.mjs";

const ID = "jabfhcolknbbdajilgpficniedhcfahc";
const PANEL = {id:ID, url:"chrome-extension://" + ID + "/architect_panel.html"};
const POPUP = {id:ID, url:"chrome-extension://" + ID + "/setup.html"};
const ask = (f, msg, sender = PANEL) => new Promise((resolve, reject) => {
  if (f.chrome.runtime.onMessage.fire(msg, sender, resolve) !== true) reject(new Error("not claimed"));
}).then(plain);
const stored = f => f.localStore.architect_panel;
const threadOf = (f, id) => stored(f).threads.find(t => t.id === id);
// The broker answers the latest request frame of `op` with `fields`, echoing its id.
async function brokerAnswers(f, op, fields) {
  await settle();
  const frame = f.sent.findLast(m => m.op === op);
  assert.ok(frame, op + " was sent");
  await f.native.onMessage.fire({id:frame.id, ...fields});
  await settle();
  return frame;
}
async function sendOn(f, thread, text, answer) {
  const reply = ask(f, {type:"panel_send", thread, text});
  const frame = await brokerAnswers(f, "owner_panel_send", answer);
  return {frame, reply:await reply};
}
const push = async (f, fields) => { await f.native.onMessage.fire({op:"panel_reply", ...fields}); await settle(); };
const acks = f => f.sent.filter(m => m.op === "panel_reply_ack").map(m => m.reply_id);

test("a send stores sending, then sent with its task id", async () => {
  const f = await codeFixture();
  const {thread} = await ask(f, {type:"panel_thread"});
  assert.match(thread, /^[A-Za-z0-9._-]{1,64}$/);
  const pending = ask(f, {type:"panel_send", thread, text:"status of #13300?"});
  await settle();
  assert.equal(threadOf(f, thread).messages[0].state, "sending");
  const frame = await brokerAnswers(f, "owner_panel_send", {ok:true, task_id:"pn-T01@1211", row_id:"row-1"});
  assert.deepEqual(Object.keys(frame).sort(), ["id", "op", "text", "thread"]);
  assert.equal(frame.thread, thread);
  assert.equal((await pending).task_id, "pn-T01@1211");
  assert.deepEqual([threadOf(f, thread).messages[0].state, threadOf(f, thread).messages[0].task_id], ["sent", "pn-T01@1211"]);
  assert.equal(f.native.closed, false, "the port stays up");
});

test("each send error code is stored on the message", async () => {
  const f = await codeFixture();
  const {thread} = await ask(f, {type:"panel_thread"});
  const codes = ["PanelNotConfigured", "PanelStateUnavailable", "PanelInboxUnavailable", "PanelTaskIdsExhausted", "InvalidRequest"];
  for (const error of codes) {
    const {reply} = await sendOn(f, thread, "hello", {ok:false, error, message:"refused"});
    assert.deepEqual([reply.ok, reply.error], [false, error]);
    const m = threadOf(f, thread).messages.find(x => x.key === reply.key);
    assert.deepEqual([m.state, m.error], ["failed", error]);
  }
  // Not connected: nothing goes out and the message fails as NotConnected.
  const down = await codeFixture({ack:false});
  const {thread:t2} = await ask(down, {type:"panel_thread"});
  const reply = await ask(down, {type:"panel_send", thread:t2, text:"hello"});
  assert.equal(reply.error, "NotConnected");
  assert.equal(down.sent.filter(m => m.op === "owner_panel_send").length, 0);
});

test("panel_status maps to the five offline states", async () => {
  const down = await codeFixture({ack:false});
  assert.equal((await ask(down, {type:"panel_status"})).state, "disconnected");
  const f = await codeFixture();
  const cases = [[{configured:false, architect_live:"unknown"}, "unconfigured"], [{configured:true, architect_live:false}, "architect_down"],
    [{configured:true, architect_live:"unknown"}, "architect_unknown"], [{configured:true, architect_live:true}, "online"]];
  for (const [status, state] of cases) {
    const reply = ask(f, {type:"panel_status"});
    const frame = await brokerAnswers(f, "panel_status", {ok:true, ...status});
    assert.deepEqual(Object.keys(frame).sort(), ["id", "op"]);
    assert.equal((await reply).state, state, JSON.stringify(status));
  }
});

test("a reply lands under its own thread and marks the message answered", async () => {
  const f = await codeFixture();
  const {thread:a} = await ask(f, {type:"panel_thread"});
  const {thread:b} = await ask(f, {type:"panel_thread"});
  await sendOn(f, a, "to a", {ok:true, task_id:"pn-T01@1211", row_id:"r1"});
  await sendOn(f, b, "to b", {ok:true, task_id:"pn-T02@1211", row_id:"r2"});
  await push(f, {thread:b, task_id:"pn-T02@1211", reply_id:"rep-1", text:"answer for b"});
  assert.deepEqual(threadOf(f, b).messages.map(m => [m.role, m.state ?? null, m.text]),
    [["owner", "answered", "to b"], ["architect", null, "answer for b"]]);
  assert.deepEqual(threadOf(f, a).messages.map(m => [m.role, m.state]), [["owner", "sent"]]);
  assert.deepEqual(acks(f), ["rep-1"]);
});

test("a repeated reply_id is stored once and acked again", async () => {
  const f = await codeFixture();
  const {thread} = await ask(f, {type:"panel_thread"});
  const reply = {thread, task_id:"pn-T01@1211", reply_id:"rep-7", text:"once"};
  await push(f, reply);
  await push(f, reply);
  assert.equal(threadOf(f, thread).messages.filter(m => m.reply_id === "rep-7").length, 1);
  assert.deepEqual(acks(f), ["rep-7", "rep-7"], "a redelivery is acked so the broker stops sending it");
});

test("a reply is acked only after it is stored", async () => {
  const f = await codeFixture();
  const order = [];
  const set = f.chrome.storage.local.set;
  f.chrome.storage.local.set = async data => { await set(data); order.push("stored"); };
  const post = f.native.postMessage.bind(f.native);
  f.native.postMessage = m => { if (m.op === "panel_reply_ack") order.push("ack"); post(m); };
  await push(f, {thread:"t-one", task_id:"pn-T01@1211", reply_id:"rep-1", text:"hi"});
  assert.deepEqual(order, ["stored", "ack"]);
  // A failed write sends no ack, so the broker delivers the reply again.
  f.chrome.storage.local.set = async () => { throw new Error("QUOTA_BYTES quota exceeded"); };
  await push(f, {thread:"t-one", task_id:"pn-T01@1211", reply_id:"rep-2", text:"lost?"});
  assert.deepEqual(acks(f), ["rep-1"]);
  assert.equal(f.native.closed, false);
});

test("a reply with no panel open is stored and acked", async () => {
  const f = await codeFixture();
  await push(f, {thread:"t-0a1b2c", task_id:"pn-T03@1211", reply_id:"rep-9", text:"while you were away"});
  assert.deepEqual(threadOf(f, "t-0a1b2c").messages.map(m => m.text), ["while you were away"]);
  assert.deepEqual(acks(f), ["rep-9"]);
  assert.equal(f.native.closed, false, "a push no longer closes the port");
  // The ack's own answer is consumed, never echoed back to the broker.
  const ack = f.sent.findLast(m => m.op === "panel_reply_ack");
  const before = f.sent.length;
  await f.native.onMessage.fire({id:ack.id, ok:true});
  await settle();
  assert.equal(f.sent.length, before);
});

test("an unknown broker op is answered with its id and a stray response is not echoed", async () => {
  const f = await codeFixture();
  assert.deepEqual(await f.command("mystery_op"), {id:"c1", ok:false, error:"InvalidOperation"});
  const before = f.sent.length;
  await f.native.onMessage.fire({id:"p-99", ok:true});
  await settle();
  assert.equal(f.sent.length, before, "an answer to no request gets no answer");
  assert.equal(f.native.closed, false);
});

test("Open Architect groups the panel's tab under Architect and reuses the group", async () => {
  const f = await codeFixture();
  assert.deepEqual(await ask(f, {type:"architect_group", tab:7}, POPUP), {ok:true});
  assert.deepEqual(await ask(f, {type:"architect_group", tab:8}, POPUP), {ok:true});
  const architect = [...f.groups.values()].filter(g => g.title === "Architect");
  assert.equal(architect.length, 1);
  assert.deepEqual([f.tabs.get(7).group, f.tabs.get(8).group], [architect[0].id, architect[0].id]);
  // The panel page may not ask for grouping, and the popup may not send panel messages.
  await assert.rejects(ask(f, {type:"architect_group", tab:7}));
  await assert.rejects(ask(f, {type:"panel_send", thread:"t-x", text:"x"}, POPUP));
});

// A minimal DOM: textContent only; assigning innerHTML throws, and `created` records every element.
function fakeDom() {
  const created = [], byId = new Map();
  const make = tag => {
    const el = {tagName:tag.toUpperCase(), children:[], className:"", hidden:false, disabled:false, value:"", style:{}, on:{}, own:"",
      get textContent() { return this.own + this.children.map(c => c.textContent).join(""); },
      set textContent(v) { this.own = String(v); this.children = []; },
      set innerHTML(_) { throw new Error("innerHTML used"); },
      append(...c) { this.children.push(...c); }, replaceChildren(...c) { this.own = ""; this.children = c; },
      addEventListener(type, fn) { this.on[type] = fn; }, scrollIntoView() {}, focus() {},
      getBoundingClientRect:() => ({top:0, bottom:0})};
    created.push(el);
    return el;
  };
  const document = {createElement:make, getElementById:id => byId.get(id) ?? byId.set(id, make("div")).get(id),
    hidden:false, on:{}, addEventListener(type, fn) { this.on[type] = fn; }};
  return {document, created, el:id => document.getElementById(id)};
}
const pageSource = await readFile(new URL("../../extension/architect_panel.js", import.meta.url), "utf8");
// #14813: loaded first, as architect_panel.html does. Its questions get no answer unless `onPage` gives one;
//   tests/extension/test_panel_page.mjs drives it in Chromium.
const attachedSource = await readFile(new URL("../../extension/architect_page.js", import.meta.url), "utf8");
// `clock.now` is the page's Date.now(). `f` binds the page to a worker fixture: it reads that worker's storage,
//   hears its writes and sends it every message but panel_status.
// `onSend` answers panel_send and `onThread` panel_thread, or throws as a stopped worker does.
async function panelPage({data, state = "online", clock = {now:0}, f, onSend, onThread, onPage = () => null} = {}) {
  const dom = fakeDom(), sent = [], intervals = [], ticks = [], heard = [];
  const {local:store} = f?.chrome.storage ?? {};
  const local = f ? {...store} : {get:async () => ({architect_panel:structuredClone(await data)})};
  if (f) {
    const set = f.chrome.storage.local.set;
    f.chrome.storage.local.set = async change => {
      await set(change);
      for (const fn of heard) fn({architect_panel:{newValue:structuredClone(stored(f))}}, "local");
    };
    // A page write goes through the same store, so a page that wrote the panel's data itself would race the worker.
    local.set = change => f.chrome.storage.local.set(change);
    local.get = keys => f.chrome.storage.local.get(keys);
  }
  const chrome = {windows:{getCurrent:async () => ({id:1})}, storage:{local, onChanged:{addListener(fn) { heard.push(fn); }}},
    runtime:{sendMessage:async msg => {
      if (["panel_page", "panel_pages"].includes(msg.type)) return onPage(plain(msg));
      sent.push(plain(msg));
      if (onSend && msg.type === "panel_send") return onSend(plain(msg));
      if (onThread && msg.type === "panel_thread") return onThread();
      return msg.type === "panel_status" ? {ok:true, state} : f ? ask(f, plain(msg)) : {ok:true}; }}};
  const context = vm.createContext({document:dom.document, chrome, Date:{now:() => clock.now}, ResizeObserver:class { observe() {} }, URL,
    setInterval:(fn, ms) => { intervals.push(ms); ticks.push(fn); return 0; }});
  for (const source of [attachedSource, pageSource]) vm.runInContext(source, context);
  await settle();
  const tabs = () => dom.el("threads").children.map(li => li.children[0]);
  return {...dom, sent, intervals, tabs, tick:async () => { for (const fn of ticks) fn(); await settle(); },
    open:title => tabs().find(b => b.textContent.startsWith(title)).on.click(),
    titles:() => tabs().map(b => b.textContent),
    selected:() => tabs().filter(b => b.className.split(" ").includes("selected")).map(b => b.textContent),
    metas:() => dom.el("messages").children.map(li => li.children[0].textContent),
    texts:() => dom.el("messages").children.map(li => li.children[1].textContent)};
}

// #14815
test("the panel names the session a page was handed to", async () => {
  const states = {}, row = {title:"Alpha", origin:"https://a.test", now:null, error:null};
  const chrome = {windows:{getCurrent:async () => ({id:1})},
    runtime:{sendMessage:async msg => msg.type === "panel_pages" ? {ok:true, pages:"ready", states} : null}};
  const context = vm.createContext({document:fakeDom().document, chrome, URL, resized:fn => fn(), renderMessages() {}, current:() => null, data:{threads:[]}});
  vm.runInContext(attachedSource, context);
  const says = async next => {
    states["row-1"] = {...row, ...next};
    await vm.runInContext("AttachedPage.poll()", context);
    return plain(vm.runInContext("AttachedPage.line({page:'row-1'})", context));
  };
  assert.equal((await says({state:"opened"})).state, "The Architect opened it.");
  const session = "helper-1";
  assert.deepEqual(await says({state:"handed", session}),
    {title:"Alpha", site:"a.test", state:"The Architect handed it to the session helper-1, which holds it now."});
  assert.equal((await says({state:"handed", session, now:"DocumentChanged"})).state,
    "The tab shows another page now, so the session helper-1 cannot use this one.");
  const again = " To share it again, attach it to a new message.";
  for (const [error, words] of Object.entries({
    HandoffReleased:"The session helper-1 is done with this page.",
    HandoffIdle:"The session helper-1 did not use this page for 5 minutes, or the clock of this Mac was changed, so it cannot use it any more.",
    HandoffEnded:"The session helper-1 no longer has this page.",
    BrowserRestarted:"Chrome restarted, so the session helper-1 cannot open this page any more.",
  })) assert.equal((await says({state:"ended", session, error})).state, words + again, error);
  assert.match((await says({state:"ended", session, error:"DocumentChanged"})).state, /^The page changed, so the session helper-1 cannot use it/);
  for (const error of ["TabNotFound", "PageExpired", "PageLinkLost", "BrowserRestarted", "UserCancelled"]) {
    assert.doesNotMatch((await says({state:"ended", session, error})).state, /Architect/, error);
  }
});

test("a reply with markup renders as text and each message shows its state and task id", async () => {
  const payload = "<img src=x onerror=\"globalThis.pwned=1\">";
  const messages = [{key:"m1", role:"owner", text:"a", state:"sending"}, {key:"m2", role:"owner", text:"b", state:"sent", task_id:"pn-T01@1211"},
    {key:"m3", role:"owner", text:"c", state:"answered", task_id:"pn-T01@1211"}, {key:"m4", role:"owner", text:"d", state:"failed", error:"PanelNotConfigured"},
    {key:"r1", role:"architect", text:payload, task_id:"pn-T01@1211", reply_id:"rep-1"}];
  const page = await panelPage({data:{threads:[{id:"t-1", title:"Thread 1", messages}], seen:["rep-1"]}});
  const items = page.el("messages").children;
  assert.deepEqual(items.map(li => li.children[0].textContent), ["You · sending…", "You · sent · task pn-T01@1211",
    "You · answered · task pn-T01@1211", "You · not sent: PanelNotConfigured", "Architect · task pn-T01@1211"]);
  assert.equal(items[4].children[1].textContent, payload);
  assert.equal(page.created.some(el => el.tagName === "IMG"), false);
});

test("each offline state shows its own label and only a reachable, configured panel may send", async () => {
  const labels = new Set();
  const expect = {disconnected:false, unconfigured:false, architect_down:true, architect_unknown:true, online:true};
  for (const [state, canSend] of Object.entries(expect)) {
    const page = await panelPage({data:{threads:[{id:"t-1", title:"T", messages:[]}], seen:[]}, state});
    assert.equal(page.el("status").className, "status " + state);
    labels.add(page.el("status").children[0].textContent);
    assert.equal(page.el("send").disabled, !canSend, state);
    assert.deepEqual(page.sent, [{type:"panel_status"}], "status is asked once at open; later polls run on the interval");
    assert.deepEqual(page.intervals, [15000]);
  }
  assert.equal(labels.size, 5);
});

test("the panel builds no markup and drives no browser API", async () => {
  for (const file of ["architect_panel.js", "panel_link.js"]) {
    const text = await readFile(new URL("../../extension/" + file, import.meta.url), "utf8");
    for (const banned of [/innerHTML/, /outerHTML/, /insertAdjacentHTML/, /\beval\s*\(/, /new Function/,
      /chrome\.debugger/, /chrome\.scripting/, /chrome\.tabs\./, /console\./]) assert.doesNotMatch(text, banned, file);
  }
});

test("Open Architect enables and opens the panel in the click, then groups the tab", async () => {
  const calls = [];
  const elements = new Map();
  const element = () => ({hidden:false, disabled:false, textContent:"", on:{}, addEventListener(t, fn) { this.on[t] = fn; }});
  const chrome = {
    runtime:{getManifest:() => ({version:"0.2.4"}), sendMessage:msg => { calls.push(["message", msg]);
      return msg.type === "status" ? new Promise(() => {}) : Promise.resolve({ok:true}); }},
    permissions:{}, tabs:{query:async () => [{id:42}]},
    sidePanel:{setOptions:async o => { calls.push(["setOptions", o]); }, open:async o => { calls.push(["open", o]); }},
  };
  const setup = await readFile(new URL("../../extension/setup.js", import.meta.url), "utf8");
  vm.runInNewContext(setup, {chrome, document:{getElementById:id => elements.get(id) ?? elements.set(id, element()).get(id)}});
  await settle();
  const button = elements.get("open-architect");
  assert.equal(button.disabled, false);
  calls.length = 0;
  button.on.click();
  // Synchronous, before any await: the click's user gesture is still live for sidePanel.open.
  assert.deepEqual(JSON.parse(JSON.stringify(calls)), [["setOptions", {tabId:42, path:"architect_panel.html", enabled:true}],
    ["open", {tabId:42}], ["message", {type:"architect_group", tab:42}]]);
});

// #13420: the wait on a sent message, the saved selection and the unread mark.
const MIN = 60000;
// What the extension stored before #13420: no selection, no unread marks.
const oldState = () => ({threads:[
  {id:"t-1", title:"Thread 1", created:1, messages:[
    {key:"m-1", role:"owner", text:"first", state:"answered", task_id:"pn-T01@1211", at:1},
    {key:"r-0", role:"architect", text:"old answer", task_id:"pn-T01@1211", reply_id:"rep-old", at:2}]},
  {id:"t-2", title:"Thread 2", created:3, messages:[
    {key:"m-2", role:"owner", text:"second", state:"sent", task_id:"pn-T02@0202", at:3}]},
], seen:["rep-old"]});
const withOldState = () => codeFixture({local:{...structuredClone(ENROLLED), architect_panel:oldState()}});

test("a sent message shows how long it has waited", async () => {
  const at = 1000000, clock = {now:at};
  const messages = [{key:"m1", role:"owner", text:"a", state:"sent", task_id:"pn-T01@1", at},
    {key:"m2", role:"owner", text:"b", state:"answered", task_id:"pn-T01@2", at},
    {key:"m3", role:"owner", text:"c", state:"failed", error:"Timeout", at}];
  const page = await panelPage({data:{threads:[{id:"t-1", title:"T", messages}], seen:[]}, clock});
  const rows = page.el("messages").children;
  const line = wait => "You · sent · task pn-T01@1 · no reply yet, waiting " + wait;
  for (const [ms, wait] of [[0, "under 1 min"], [59999, "under 1 min"], [MIN, "1 min"], [10 * MIN, "10 min"], [60 * MIN, "1 h 0 min"],
    [125 * MIN, "2 h 5 min"], [27 * 60 * MIN, "1 d 3 h"], [-5 * MIN, "under 1 min"]]) {
    clock.now = at + ms;
    await page.tick();
    assert.equal(page.metas()[0], line(wait), String(ms));
  }
  assert.deepEqual(page.metas().slice(1), ["You · answered · task pn-T01@2", "You · not confirmed: Timeout"]);
  assert.equal(page.el("messages").children, rows, "an advancing wait does not rebuild the list");
  // The list is a live region: the wait must not be announced each time it advances.
  assert.equal(page.created.findLast(el => el.className === "wait").ariaLive, "off");
  assert.doesNotMatch(page.metas()[0], /received|read|seen|delivered/i);
});

test("the selected thread survives a panel reload", async () => {
  const f = await withOldState();
  const first = await panelPage({f});
  assert.deepEqual(first.selected(), ["Thread 1"]);
  first.open("Thread 2");
  await settle();
  const second = await panelPage({f});
  assert.deepEqual([second.selected(), second.texts()], [["Thread 2"], ["second"]]);
  // A new thread is selected, and stays selected.
  second.el("new-thread").on.click();
  await settle();
  assert.deepEqual(second.selected(), ["Thread 3"]);
  assert.deepEqual((await panelPage({f})).selected(), ["Thread 3"]);
});

test("a saved thread that no longer exists falls back to the first thread", async () => {
  for (const selected of ["t-gone", 7, null, {id:"t-2"}]) {
    const page = await panelPage({data:{...oldState(), selected}});
    assert.deepEqual([page.selected(), page.texts()], [["Thread 1"], ["first", "old answer"]], JSON.stringify(selected));
  }
  assert.deepEqual((await panelPage({data:{threads:[], seen:[], selected:"t-gone"}})).selected(), []);
  const f = await withOldState();
  assert.deepEqual(await ask(f, {type:"panel_select", thread:"t-gone"}), {ok:false, error:"UnknownThread"});
  assert.equal(stored(f).selected, undefined);
});

test("a reply for another thread marks it unread and leaves the open thread unchanged", async () => {
  const f = await withOldState();
  const page = await panelPage({f});
  const before = page.el("messages").children;
  await push(f, {thread:"t-2", task_id:"pn-T02@0202", reply_id:"rep-2", text:"answer two"});
  assert.deepEqual(page.titles(), ["Thread 1", "Thread 2 · new reply"], "the mark is text, not colour alone");
  assert.deepEqual(page.selected(), ["Thread 1"]);
  assert.equal(page.el("messages").children, before, "the open thread is not rebuilt");
  const reloaded = await panelPage({f});
  assert.deepEqual(reloaded.titles(), ["Thread 1", "Thread 2 · new reply"], "the mark survives a reload");
});

test("opening an unread thread clears its mark", async () => {
  const f = await withOldState();
  const page = await panelPage({f});
  await push(f, {thread:"t-2", task_id:"pn-T02@0202", reply_id:"rep-2", text:"answer two"});
  page.open("Thread 2");
  await settle();
  assert.deepEqual([page.titles(), page.texts()], [["Thread 1", "Thread 2"], ["second", "answer two"]]);
  const reloaded = await panelPage({f});
  assert.deepEqual([reloaded.titles(), reloaded.selected()], [["Thread 1", "Thread 2"], ["Thread 2"]]);
});

test("a reply to the open thread is read only while the panel is visible", async () => {
  const f = await withOldState();
  const page = await panelPage({f});
  await push(f, {thread:"t-1", task_id:"pn-T01@1", reply_id:"rep-3", text:"seen at once"});
  assert.deepEqual([page.titles(), threadOf(f, "t-1").unread], [["Thread 1", "Thread 2"], undefined]);
  // The panel of a background tab stays loaded but hidden; nobody has seen its reply.
  page.document.hidden = true;
  await push(f, {thread:"t-1", task_id:"pn-T01@1", reply_id:"rep-4", text:"not seen"});
  assert.equal(threadOf(f, "t-1").unread, "rep-4");
  page.document.hidden = false;
  page.document.on.visibilitychange();
  await settle();
  assert.equal(threadOf(f, "t-1").unread, undefined);
  // Reading an earlier reply does not clear the mark of a later one.
  page.document.hidden = true;
  await push(f, {thread:"t-1", task_id:"pn-T01@1", reply_id:"rep-5", text:"later"});
  await ask(f, {type:"panel_read", thread:"t-1", reply_id:"rep-4"});
  assert.equal(threadOf(f, "t-1").unread, "rep-5");
});

test("state stored before the upgrade loads whole and shows nothing unread", async () => {
  const f = await withOldState();
  const page = await panelPage({f});
  assert.deepEqual([page.titles(), page.texts()], [["Thread 1", "Thread 2"], ["first", "old answer"]]);
  page.open("Thread 2");
  await settle();
  // An old reply redelivered is acked, not stored or flagged again; a new one is stored.
  await push(f, {thread:"t-1", task_id:"pn-T01@1211", reply_id:"rep-old", text:"old answer"});
  assert.deepEqual(page.titles(), ["Thread 1", "Thread 2"]);
  assert.deepEqual(plain({...stored(f), selected:undefined}), plain(oldState()), "nothing stored before is changed or lost");
  assert.equal(stored(f).selected, "t-2");
  await push(f, {thread:"t-1", task_id:"pn-T01@1211", reply_id:"rep-new", text:"new answer"});
  assert.deepEqual(threadOf(f, "t-1").messages.map(m => m.text), ["first", "old answer", "new answer"]);
  assert.deepEqual([acks(f), plain(stored(f).seen)], [["rep-old", "rep-new"], ["rep-old", "rep-new"]]);
});

test("saving the selection and read marks never overwrites a reply stored at the same time", async () => {
  const f = await withOldState();
  const page = await panelPage({f});
  // Each read-modify-write now spans several turns, so an unserialized second writer would lose an update.
  const {local:store} = f.chrome.storage, {get, set} = store;
  const slow = fn => async arg => { await new Promise(r => setImmediate(r)); const out = await fn(arg); await new Promise(r => setImmediate(r)); return out; };
  Object.assign(store, {get:slow(get), set:slow(set)});
  const ids = Array.from({length:12}, (_, i) => "rep-c" + i);
  for (const [i, reply_id] of ids.entries()) {
    page.open(i % 2 ? "Thread 1" : "Thread 2");
    void f.native.onMessage.fire({op:"panel_reply", thread:i % 3 ? "t-1" : "t-2", task_id:"pn-T01@9", reply_id, text:reply_id});
    if (i % 4 === 0) await new Promise(r => setImmediate(r));
  }
  for (let i = 0; i < 20; i++) await settle();
  const texts = stored(f).threads.flatMap(t => t.messages.map(m => m.text));
  assert.deepEqual(texts.filter(t => t.startsWith("rep-c")).sort(), [...ids].sort());
  assert.deepEqual([...acks(f)].sort(), [...ids].sort());
  assert.equal(stored(f).selected, "t-1", "the last click wins");
  assert.deepEqual(page.titles(), ["Thread 1", "Thread 2 · new reply"].map((t, i) => stored(f).threads[i].unread ? t : t.split(" · ")[0]));
  assert.equal(stored(f).threads[0].unread, undefined, "the open thread is read");
});

// #13300: the redesigned page. Its keyboard, focus and layout are tested in tests/extension/test_architect_panel.mjs.
const oneThread = (messages = []) => ({threads:[{id:"t-1", title:"Thread 1", messages}], seen:[]});
async function submit(page, text) {
  page.el("text").value = text;
  page.el("composer").on.submit({preventDefault() {}});
  await settle();
}

test("the composer says that hidden content, passwords and readable frames go along, and to whom, and still says so as the message leaves", async () => {
  const rule = "This gives the Architect, and one session it names, access to this page only, hidden content, field values such as passwords "
    + "and the frames Trusty Browser can read included, for 30 minutes at most and not after it changes. Their other browser access stays as it is.";
  const card = {page:{tab:7, document:"d", url:"https://a.test/", origin:"https://a.test", title:"Synthetic"}, denied:0};
  const atSend = [];
  const page = await panelPage({data:oneThread(), onPage:() => ({ok:true, card, pages:"ready", states:{}}), onSend:msg => {
    atSend.push([msg.page?.tab, page.el("page").hidden, page.el("page-note").textContent]);
    return {ok:true};
  }});
  assert.equal(page.el("page-note").textContent, rule);
  await submit(page, "look at this");
  assert.deepEqual(atSend, [[7, false, rule]]);
});

test("what goes with the page is the text on the screen at the send, not what the panel meant to show", async () => {
  const card = {page:{tab:7, document:"d", url:"https://a.test/", origin:"https://a.test", title:"Synthetic"}, denied:0};
  const told = [];
  const page = await panelPage({data:oneThread(), onPage:() => ({ok:true, card, pages:"ready", states:{}}), onSend:msg => { told.push(msg.told); return {ok:true}; }});
  const note = page.el("page-note"), shown = note.textContent;
  await submit(page, "one");
  note.textContent = "other words";
  await submit(page, "two");
  note.textContent = shown;
  page.el("page").hidden = true;
  await submit(page, "three");
  assert.match(shown, /one session it names/);
  assert.deepEqual(told, [shown, "other words", ""]);
});
const DENIES = /not sent|not delivered|did not reach|not reach/i;

test("a refused send keeps the text and says it was not sent", async () => {
  const f = await withOldState();
  const page = await panelPage({f});
  await submit(page, "bad \u0001 text");
  assert.equal(page.el("text").value, "bad \u0001 text");
  assert.match(page.el("notice").textContent, /^Not sent\. The text is too long or holds characters/);
  assert.deepEqual(page.texts(), ["first", "old answer"], "nothing was stored");
  assert.equal(page.el("send").disabled, false, "the owner can correct it and send again");
  // Text typed while the send was open is kept too.
  let refuse;
  const typing = await panelPage({data:oneThread(), onSend:() => new Promise(done => { refuse = done; })});
  await submit(typing, "one");
  assert.equal(typing.el("send").disabled, true);
  typing.el("text").value = "two";
  refuse({ok:false, error:"UnknownThread"});
  await settle();
  assert.equal(typing.el("text").value, "one\n\ntwo");
});

test("a lost answer never says the message was not sent", async () => {
  // A worker that stopped, no answer, and a write that failed after the request: each can follow a delivery.
  const lost = {stopped:() => { throw new Error("The message port closed before a response was received."); },
    silent:() => undefined, late:() => ({ok:false, error:"Failed"})};
  for (const [name, onSend] of Object.entries(lost)) {
    const page = await panelPage({data:oneThread(), onSend});
    await submit(page, "hello");
    assert.equal(page.el("text").value, "hello", name);
    assert.match(page.el("notice").textContent, /may have reached the Architect/, name);
    assert.doesNotMatch(page.el("notice").textContent, DENIES, name);
  }
});

test("a stored failure explains its error and claims non-delivery only for a refusal", async () => {
  const refused = ["PanelNotConfigured", "PanelStateUnavailable", "PanelInboxUnavailable", "PanelTaskIdsExhausted", "InvalidRequest"];
  const open = ["Timeout", "NotConnected", "SendFailed", "constructor"];
  const messages = [...refused, ...open].map((error, i) => ({key:"m" + i, role:"owner", text:"x", state:"failed", error, at:1}));
  const page = await panelPage({data:oneThread(messages)});
  const notes = page.el("messages").children.map(li => li.children[2]?.textContent ?? "");
  for (const [i, error] of refused.entries()) assert.match(notes[i], /^Not sent\. ./, error);
  assert.deepEqual(page.metas(), [...refused.map(e => "You · not sent: " + e), ...open.map(e => "You · not confirmed: " + e)]);
  for (const [i, error] of open.entries()) {
    assert.match(notes[refused.length + i], /may have reached the Architect/, error);
    assert.doesNotMatch(notes[refused.length + i], DENIES, error);
  }
});

test("markup in a title, a message and an error renders as text", async () => {
  const payload = "<img src=x onerror=alert(1)>";
  const data = {seen:[], threads:[{id:"t-1", title:payload, messages:[{key:"m", role:"owner", text:payload, state:"failed", error:payload}]}]};
  const page = await panelPage({data});
  assert.deepEqual([page.titles(), page.texts(), page.metas()], [[payload], [payload], ["You · not confirmed: " + payload]]);
  assert.equal(page.created.some(el => el.tagName === "IMG"), false);
});

test("a poll that finds the same state does not announce it again", async () => {
  const page = await panelPage({data:oneThread(), state:"architect_down"});
  const label = page.el("status").children[0];
  await page.tick();
  assert.equal(page.el("status").children[0], label);
});

// Fix round: whose text the composer holds. `gate` keeps one answer back until the test lets it go.
function gate() {
  let open;
  const until = new Promise(done => { open = done; });
  return {until, open:async () => { open(); await settle(); }};
}
const sends = page => page.sent.filter(m => m.type === "panel_send").map(m => [m.thread, m.text]);

test("text typed while the first chat is made is kept", async () => {
  const f = await codeFixture(), made = gate();
  const page = await panelPage({f, onSend:() => ({ok:true, key:"m-1", task_id:"pn-T01@1"}),
    onThread:async () => { const reply = await ask(f, {type:"panel_thread"}); await made.until; return reply; }});
  await submit(page, "first");
  page.el("text").value = "typed meanwhile";
  await made.open();
  assert.deepEqual(sends(page), [[stored(f).threads[0].id, "first"]]);
  assert.deepEqual([page.el("text").value, page.selected()], ["typed meanwhile", ["Thread 1"]]);
});

test("text put back after a lost answer stays with its chat", async () => {
  const f = await withOldState(), lost = gate();
  let answer = async () => { await lost.until; throw new Error("The message port closed"); };
  const page = await panelPage({f, onSend:() => answer()});
  await submit(page, "for one");
  page.open("Thread 2");
  page.el("text").value = "for two";
  await lost.open();
  assert.equal(page.el("text").value, "for two");
  assert.match(page.el("notice").textContent, /^Thread 1: .*may have reached the Architect.* The text is kept in that chat\.$/);
  answer = () => ({ok:true, key:"m-2", task_id:"pn-T02@1"});
  await submit(page, page.el("text").value);
  assert.deepEqual(sends(page), [["t-1", "for one"], ["t-2", "for two"]]);
  page.open("Thread 1");
  assert.equal(page.el("text").value, "for one");
  assert.match(page.el("notice").textContent, /^No confirmation came back/);
  page.open("Thread 2");
  assert.deepEqual([page.el("text").value, page.el("notice").textContent], ["", ""]);
});

test("a switch while the first chat is made keeps each text with its chat", async () => {
  const f = await codeFixture(), made = gate();
  const page = await panelPage({f, onSend:() => { throw new Error("The message port closed"); },
    onThread:async () => { const reply = await ask(f, {type:"panel_thread"}); await made.until; return reply; }});
  await submit(page, "for the new chat");
  page.el("text").value = "more for it";
  // A chat made by a reply arrives, and the owner opens it before the first one's answer.
  await push(f, {thread:"t-other", task_id:"pn-T09@1", reply_id:"rep-o", text:"other"});
  page.open("t-other");
  page.el("text").value = "for the other";
  await made.open();
  const id = stored(f).threads[0].id;
  assert.notEqual(id, "t-other");
  assert.deepEqual(sends(page), [[id, "for the new chat"]]);
  assert.deepEqual([page.selected(), page.el("text").value], [["t-other"], "for the other"], "the owner's chat stays open");
  page.open("Thread 1");
  assert.equal(page.el("text").value, "for the new chat\n\nmore for it");
});

test("a first chat that cannot be made keeps the text and says so", async () => {
  const failing = () => ({ok:false, error:"Failed"});
  const page = await panelPage({data:{threads:[], seen:[]}, onThread:failing});
  await submit(page, "hello");
  assert.deepEqual(sends(page), []);
  assert.equal(page.el("text").value, "hello");
  assert.equal(page.el("notice").textContent, "Not sent. Could not start a new chat: Failed");
  assert.equal(page.el("send").disabled, false);
  // With another chat open by then, the text waits for the next new chat.
  const f = await codeFixture(), made = gate();
  let make = async () => { await made.until; return failing(); };
  const other = await panelPage({f, onThread:() => make()});
  await submit(other, "hello");
  await push(f, {thread:"t-other", task_id:"pn-T09@1", reply_id:"rep-o", text:"other"});
  other.open("t-other");
  await made.open();
  assert.equal(other.el("text").value, "");
  assert.match(other.el("notice").textContent, /^Not sent\. .* The text is kept for your next new chat\.$/);
  make = () => ask(f, {type:"panel_thread"});
  other.el("new-thread").on.click();
  await settle();
  assert.deepEqual([other.selected(), other.el("text").value], [["Thread 2"], "hello"]);
});

test("text held for a new chat joins the composer when that chat is already open", async () => {
  const f = await codeFixture(), made = gate();
  const page = await panelPage({f, onSend:() => ({ok:true, key:"m-1", task_id:"pn-T01@1"}),
    onThread:async () => { const reply = await ask(f, {type:"panel_thread"}); await made.until; return reply; }});
  await submit(page, "first");
  page.el("text").value = "typed before";
  // The worker's write shows the chat in the history before its answer comes.
  page.open("Thread 1");
  page.el("text").value = "typed after";
  await made.open();
  assert.equal(page.el("text").value, "typed before\n\ntyped after");
  await push(f, {thread:"t-other", task_id:"pn-T09@1", reply_id:"rep-o", text:"other"});
  page.open("t-other");
  page.open("Thread 1");
  assert.equal(page.el("text").value, "typed before\n\ntyped after", "a switch and back keeps it");
});

test("text for a chat that is no longer stored waits for the next new chat", async () => {
  const f = await withOldState(), answered = gate();
  const page = await panelPage({f, onSend:async () => { await answered.until; return {ok:false, error:"UnknownThread"}; }});
  await submit(page, "homeless");
  page.open("Thread 2");
  await settle();
  await f.chrome.storage.local.set({architect_panel:{seen:[], threads:oldState().threads.slice(1)}});
  await answered.open();
  assert.equal(page.el("text").value, "");
  assert.equal(page.el("notice").textContent, "Not sent. This chat is no longer stored. The text is kept for your next new chat.");
  page.el("new-thread").on.click();
  await settle();
  assert.equal(page.el("text").value, "homeless");
});

test("a state in which messages queue says so and the others name the step to take", async () => {
  const says = {disconnected:/^Open .* and select Connect\.$/, unconfigured:/^Check the Architect panel setup on this machine\.$/, architect_down:/messages queue/, architect_unknown:/messages queue/};
  for (const [state, detail] of Object.entries(says)) {
    const page = await panelPage({data:oneThread(), state});
    assert.match(page.el("status").children[1].textContent, detail, state);
    // The service answers this for a missing configuration and for unreadable panel state alike.
    if (state === "unconfigured") assert.doesNotMatch(page.el("status").textContent, /not configured/i);
    assert.equal(/queue/.test(page.el("status").children[1].textContent), !page.el("send").disabled, state);
  }
});

// #14813: the page line of each message in the list, null for a message without one.
const pageStates = page => page.el("messages").children.map(li => li.children.find(c => c.className === "page-state")?.textContent ?? null);
const WAITS = "The Architect has not opened it yet.", LOST = "The link to the attached page has ended.";
const RESTARTED = "Trusty Browser restarted, so the Architect cannot open this page any more. To share it again, attach it to a new message.";

test("a page link is called ended only by an answer to a question asked after the send", async () => {
  const f = await codeFixture({tabs:{7:{origin:"https://a.test", title:"Alpha", active:true}}}), rows = [];
  f.perms.held = true;
  await ask(f, {type:"panel_thread"});
  let lost = false;
  const onPage = msg => { if (lost) throw new Error("The worker stopped."); return ask(f, msg); };
  const question = () => f.sent.findLast(m => m.op === "panel_pages").id;
  const answer = async id => { await f.native.onMessage.fire({id, ok:true, ready:true, pages:rows}); await settle(); };
  const send = async (page, row_id) => {
    await submit(page, row_id);
    rows.push({row_id, state:"waiting", error:null});
    const frame = await brokerAnswers(f, "owner_panel_send", {ok:true, task_id:"pn-T01@1", row_id});
    assert.equal(frame.page?.title, "Alpha", "the page went along");
  };
  const page = await panelPage({f, onPage});
  await answer(question());
  // The message is stored with its row, and the answer about it is held back.
  await send(page, "row-1");
  assert.equal(threadOf(f, page.sent.at(-1).thread).messages[0].page, "row-1");
  assert.deepEqual(pageStates(page), [null], "sent, and not asked yet");
  await answer(question());
  assert.deepEqual(pageStates(page), [WAITS]);
  // A question from before the second send is answered after it, and a later one fails.
  await page.tick();
  const before = question();
  await send(page, "row-2");
  const after = question();
  await answer(before);
  assert.deepEqual(pageStates(page), [WAITS, null], "an older question knows nothing of the second page");
  lost = true;
  await page.tick();
  assert.deepEqual(pageStates(page), [WAITS, null], "a question without an answer ends no link");
  lost = false;
  await answer(after);
  assert.deepEqual(pageStates(page), [WAITS, WAITS]);
  // Two questions answered in the other order: the later one stands.
  await page.tick();
  const early = question();
  await send(page, "row-3");
  await answer(question());
  await answer(early);
  assert.deepEqual(pageStates(page), [WAITS, WAITS, WAITS]);
  // A broker that restarted, and a worker that lost its rows, here and after a reload of the panel.
  rows.length = 0;
  await page.tick();
  await answer(question());
  assert.deepEqual(pageStates(page), [RESTARTED, RESTARTED, RESTARTED]);
  delete f.sessionStore.architect_pages;
  await page.tick();
  await answer(question());
  assert.deepEqual(pageStates(page), [LOST, LOST, LOST]);
  const reloaded = await panelPage({f, onPage});
  assert.deepEqual(pageStates(reloaded), [null, null, null], "not asked since the reload");
  await answer(question());
  assert.deepEqual(pageStates(reloaded), [LOST, LOST, LOST]);
});

test("the first answer after a reload covers messages that are slow to load", async () => {
  const stored = gate(), messages = [{key:"m", role:"owner", text:"x", state:"sent", task_id:"pn-T01@1", at:0, page:"row-1"}];
  const page = await panelPage({data:stored.until.then(() => oneThread(messages)), onPage:() => ({ok:true, card:{blocked:"no_tab"}, pages:"ready", states:{}})});
  await stored.open();
  assert.deepEqual(pageStates(page), [LOST]);
});
