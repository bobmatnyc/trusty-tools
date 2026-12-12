// #13300 P2: the Architect side panel. The worker runs in the shared fixture (fake Chrome and native port); the
//   popup and the panel page run in a vm against a minimal fake DOM.
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {codeFixture, plain, settle} from "./fixture.mjs";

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
    const el = {tagName:tag.toUpperCase(), children:[], className:"", hidden:false, disabled:false, value:"", on:{}, own:"",
      get textContent() { return this.own + this.children.map(c => c.textContent).join(""); },
      set textContent(v) { this.own = String(v); this.children = []; },
      set innerHTML(_) { throw new Error("innerHTML used"); },
      append(...c) { this.children.push(...c); }, replaceChildren(...c) { this.own = ""; this.children = c; },
      addEventListener(type, fn) { this.on[type] = fn; }};
    created.push(el);
    return el;
  };
  const document = {createElement:make, getElementById:id => byId.get(id) ?? byId.set(id, make("div")).get(id)};
  return {document, created, el:id => document.getElementById(id)};
}
const pageSource = await readFile(new URL("../../extension/architect_panel.js", import.meta.url), "utf8");
async function panelPage({data, state = "online"} = {}) {
  const dom = fakeDom(), sent = [], intervals = [];
  const chrome = {storage:{local:{get:async () => ({architect_panel:structuredClone(data)})}, onChanged:{addListener(){}}},
    runtime:{sendMessage:async msg => { sent.push(plain(msg)); return msg.type === "panel_status" ? {ok:true, state} : {ok:true}; }}};
  vm.runInNewContext(pageSource, {document:dom.document, chrome, setInterval:(fn, ms) => { intervals.push(ms); return 0; }});
  await settle();
  return {...dom, sent, intervals};
}

test("a reply with markup renders as text and each message shows its state and task id", async () => {
  const payload = "<img src=x onerror=\"globalThis.pwned=1\">";
  const messages = [{key:"m1", role:"owner", text:"a", state:"sending"}, {key:"m2", role:"owner", text:"b", state:"sent", task_id:"pn-T01@1211"},
    {key:"m3", role:"owner", text:"c", state:"answered", task_id:"pn-T01@1211"}, {key:"m4", role:"owner", text:"d", state:"failed", error:"PanelNotConfigured"},
    {key:"r1", role:"architect", text:payload, task_id:"pn-T01@1211", reply_id:"rep-1"}];
  const page = await panelPage({data:{threads:[{id:"t-1", title:"Thread 1", messages}], seen:["rep-1"]}});
  const items = page.el("messages").children;
  assert.deepEqual(items.map(li => li.children[0].textContent), ["You · sending…", "You · sent · task pn-T01@1211",
    "You · answered · task pn-T01@1211", "You · failed: PanelNotConfigured", "Architect · task pn-T01@1211"]);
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
    runtime:{getManifest:() => ({version:"0.2.3"}), sendMessage:msg => { calls.push(["message", msg]);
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
