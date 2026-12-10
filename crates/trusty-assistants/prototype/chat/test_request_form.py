"""Page-side checks for an assistant's request as a form, and the waiting counts (issue 12453 Part F).

Why: the owner answers or dismisses a request from its turn and sees how many
wait, per thread and per project. The form must come only from the request the
server stored on the turn, must set every server string as text, and must never
read as answered unless the server said so.
What: runs the page's own script under Node against a stand-in DOM (the
``test_reply_render.py`` approach) with a stateful fetch stub that plays the
README contract ("Requests for a response"): a thread with open, answered,
dismissed, fence-only and malformed requests; the answer and dismiss routes
with refusals; a failed answer turn that reopens its request; a new
request arriving on a streamed turn; and answer streams lost before or after
they opened (cancel only an unopened one; show the saved state).
Limits: the stand-in DOM does no layout and no real keyboard; the form is
submitted through its own ``onsubmit``, the path Enter and the submit button take.
Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_request_form`` from this directory.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from typing import Any, Iterator

PAGE = Path(__file__).resolve().parent / "static" / "index.html"

HARNESS = r"""
const fs = require("fs");
const html = fs.readFileSync(process.argv[2], "utf8");
const BREAK = process.argv[3] || "";
let code = html.slice(html.lastIndexOf("<script>") + 8, html.lastIndexOf("</script>"));
let innerHTMLWrites = 0;
function node(tag) {
  const t = { tagName: String(tag).toLowerCase(), children: [], attrs: {}, dataset: {}, style: {},
    hidden: false, value: "", disabled: false, className: "", _text: "", type: "", id: "", name: "",
    htmlFor: "", checked: false, required: false, noValidate: false, title: "" };
  const p = new Proxy(t, {
    get(o, k) { if (k in o) return o[k]; if (typeof k === "symbol") return undefined; return () => node("x"); },
    set(o, k, v) { if (k === "innerHTML" || k === "outerHTML") innerHTMLWrites++; o[k] = v; return true; },
  });
  t.append = (...xs) => xs.forEach((x) => t.children.push(typeof x === "string" ? text(x) : x));
  t.replaceChildren = (...xs) => { t.children = []; t.append(...xs); };
  t.setAttribute = (k, v) => { t.attrs[k] = String(v); };
  t.getAttribute = (k) => t.attrs[k];
  t.classList = { add(c) { t.className += " " + c; }, remove(c) { t.className = t.className.split(" ").filter((x) => x !== c).join(" "); } };
  Object.defineProperty(t, "textContent", {
    get() { return t._text + t.children.map((c) => c.textContent).join(""); },
    set(v) { t.children = []; t._text = String(v); } });
  return p;
}
const text = (s) => ({ tagName: "#text", children: [], textContent: String(s) });
const byId = {};
global.document = { getElementById: (id) => (byId[id] = byId[id] || node("div")),
  createElement: (tag) => node(tag), createElementNS: (ns, tag) => node(tag), createTextNode: text };
global.window = global;
Object.defineProperty(globalThis, "navigator", { value: { clipboard: { writeText: async () => {} } }, configurable: true });
document.body = node("body"); document.execCommand = () => true;
global.isSecureContext = true;
const sources = [];
global.EventSource = function (url) { this.url = url; this.l = {}; sources.push(this); };
EventSource.prototype.addEventListener = function (k, f) { this.l[k] = f; };
EventSource.prototype.close = function () {};

// The server model: synthetic fixtures only.
const copy = (x) => JSON.parse(JSON.stringify(x));
const SLOT = { name: "slot", label: "Slot", kind: "choice", choices: ["morning", "after <i>noon</i>"], required: true };
const REMOTE = { name: "remote", label: "Remote?", kind: "bool", required: true };
const NOTE = { name: "note", label: "Note", kind: "text", required: false };
const TITLE = { name: "title", label: "Title <b>x</b>", kind: "text", required: true };
const R1 = { id: "pick-slot", question: "Which slot suits the review?\n<script>alert(1)</script>", fields: [SLOT, REMOTE, NOTE, TITLE] };
const fence = (o) => "Please pick.\n\n```ta-request\n" + JSON.stringify(o) + "\n```\n";
const A = "thr_" + "a".repeat(16), B = "thr_" + "b".repeat(16), C = "thr_" + "c".repeat(16);
const turn = (id, reply, request) => Object.assign({ turn_id: id, at: "09:00", text: "q " + id, attachments: [], reply, state: "done" }, request ? { request } : {});
const threadA = { id: A, assistant: "uat", name: "Plans", name_source: "model", project: "alpha", updated: 3, turns: [
  turn("r1", fence(R1), Object.assign(copy(R1), { status: "open" })),
  turn("r2", fence(R1), Object.assign(copy(R1), { status: "answered", values: { slot: "morning", remote: true, title: "Plan <b>B</b>" }, answer_turn: "turn_x", answered_at: 1 })),
  turn("r3", fence({ id: "drop-me", question: "Drop it?", fields: [NOTE] }), { id: "drop-me", question: "Drop it?", fields: [copy(NOTE)], status: "dismissed", dismissed_at: 1 }),
  turn("r4", fence(R1)),
  turn("r5", fence(R1), { id: "pick-slot", question: "Q", fields: [{ name: "x y", label: "L", kind: "text", required: false }], status: "open" }),
  turn("r6", fence(R1), { id: "bad id", question: "Q", fields: [copy(NOTE)], status: "open" }),
  turn("r7", fence(R1), Object.assign(copy(R1), { status: "open" })),
] };
// "fields": field names that collide with ids or with Object.prototype, lost answer streams, and an
// old thread file whose server counts a malformed open request.
const MODE = process.argv[4] || "";
const G2 = { id: "ids", question: "Pick ids?", fields: [{ name: "q", label: "Q field", kind: "text", required: false },
  { name: "a", label: "A field", kind: "choice", choices: ["one", "two"], required: false }, { name: "a-0", label: "A0 field", kind: "text", required: false }] };
const G6 = { id: "proto", question: "Proto names?", fields: [{ name: "constructor", label: "Constructor field", kind: "text", required: false },
  { name: "__proto__", label: "Proto field", kind: "text", required: true }, { name: "toString", label: "ToString field", kind: "text", required: false },
  { name: "hasOwnProperty", label: "Own field", kind: "choice", choices: ["yes", "no"], required: false }] };
const G4 = { id: "done-one", question: "Word?", fields: [{ name: "word", label: "Word", kind: "text", required: true }] };
if (MODE === "fields") threadA.turns = [turn("g1", fence(G2), Object.assign(copy(G2), { status: "open" })),
  turn("g2", fence(G6), Object.assign(copy(G6), { status: "open" })),
  turn("g3", fence(G4), { id: "bad", question: "Q", fields: [{ name: "x y", label: "L", kind: "text", required: false }], status: "open" }),
  turn("g4", fence(G4), Object.assign(copy(G4), { status: "open" }))];
// "stream": five open one-field requests, each answered once, its answer stream lost before or after it opened.
const S = (n) => ({ id: "s" + n, question: "Word " + n + "?", fields: [{ name: "word", label: "Word", kind: "text", required: true }] });
if (MODE === "stream") threadA.turns = [1, 2, 3, 4, 5].map((n) => turn("s" + n, fence(S(n)), Object.assign(S(n), { status: "open" })));
// r5 and r6 are malformed requests the server would never store; they count for nothing. The "fields"
// server is an old one: it counts its malformed open request (g3).
const MALFORMED = MODE === "fields" ? [] : ["r5", "r6"];
const waiting = (t) => t.turns.filter((x) => x.request && x.request.status === "open" && !MALFORMED.includes(x.turn_id)).length;
const summary = (t) => ({ id: t.id, assistant: t.assistant, name: t.name, name_source: t.name_source, project: t.project, updated: t.updated, turn_count: t.turns.length, waiting: waiting(t) });
const listed = () => [summary(threadA),
  { id: B, assistant: "uat", name: "Other", name_source: "model", project: "alpha", updated: 2, waiting: 1 },
  { id: C, assistant: "uat", name: "Third", name_source: "model", project: "beta", updated: 1, waiting: 0 }];
const posts = [];
let answerMode = null, dismissMode = null, cancelMode = null, turnN = 0, answerN = 0, threadReject = false;
const reply = (status, body) => ({ ok: status === 200, status, json: async () => body });
const byTurn = (id) => threadA.turns.find((t) => t.turn_id === id);
// The server stores a blank optional field by leaving it out (owner_requests.check_values).
const stored = (values) => { const o = JSON.parse(JSON.stringify(values)); Object.keys(o).forEach((k) => { if (o[k] === null) delete o[k]; }); return o; };
global.fetch = async (url, opts) => {
  if (opts && opts.method === "POST") posts.push({ url, body: JSON.parse(opts.body) });
  const cancel = /^\/api\/assistants\/uat\/chat\/cancel\/([^/]+)$/.exec(url);
  if (cancel) { // README cancel route: a turn not yet saved is saved interrupted and its request reopens
    if (cancelMode === "reject") throw new TypeError("Failed to fetch");
    const t = byTurn(cancel[1]);
    if (t.state === "done") return reply(200, { turn_id: t.turn_id, state: "done" });
    t.state = "interrupted";
    threadA.turns.forEach((x) => { if (x.request && x.request.answer_turn === t.turn_id) {
      x.request.status = "open"; delete x.request.values; delete x.request.answer_turn; delete x.request.answered_at; } });
    return reply(200, { turn_id: t.turn_id, state: "interrupted" });
  }
  const m = /^\/api\/assistants\/uat\/threads\/([^/]+)\/turns\/([^/]+)\/request\/(answer|dismiss)$/.exec(url);
  if (m) {
    const mode = m[3] === "answer" ? answerMode : dismissMode;
    if (mode === "reject") throw new TypeError("Failed to fetch");
    if (mode) return reply(mode.status, { error: mode.error });
    const t = byTurn(m[2]), body = JSON.parse(opts.body);
    if (m[3] === "dismiss") { t.request.status = "dismissed"; t.request.dismissed_at = 2; return reply(200, { request: copy(t.request), thread: summary(threadA) }); }
    answerN += 1; const ta = "TA" + (answerN > 1 ? answerN : "");
    Object.assign(t.request, { status: "answered", values: stored(body.values), answer_turn: ta, answered_at: 2 });
    threadA.turns.push(Object.assign(turn(ta, ""), { text: "answer", state: "streaming" }));
    return reply(200, { turn_id: ta, attachments: [], thread: summary(threadA), request: copy(t.request) });
  }
  if (url === "/api/assistants/uat/chat/turn") {
    turnN += 1; const id = "T" + turnN;
    threadA.turns.push(Object.assign(turn(id, ""), { state: "streaming" }));
    return reply(200, { turn_id: id, attachments: [], thread: summary(threadA) });
  }
  if (url === "/api/assistants/uat/threads/" + A) {
    if (threadReject) { if (!out.h1_at_read) out.h1_at_read = { block: ser(blockOf(0)), list: listInfo() }; throw new TypeError("Failed to fetch"); }
    return reply(200, copy(threadA));
  }
  if (/^\/api\/threads/.test(url)) return reply(200, { threads: listed(), projects: [] });
  return reply(200, { mode: "console", backend: "console", default: "uat", assistants: [{ id: "uat", name: "Uat", instructions: "", answering: 0 }] });
};
const tick = () => new Promise((r) => setTimeout(r, 20));
const walk = (n, f) => { if (!n) return; f(n); (n.children || []).forEach((c) => walk(c, f)); };
const ser = (n) => n.tagName === "#text" ? n.textContent : { tag: n.tagName, cls: n.className, type: n.type, id: n.id, name: n.name,
  for: n.htmlFor, value: n.value, checked: n.checked, required: n.required, hidden: n.hidden, disabled: n.disabled,
  role: n.attrs.role, labelledby: n.attrs["aria-labelledby"], tabindex: n.attrs.tabindex || null, state: n.dataset.state,
  own: n._text, text: n.textContent, kids: n.children.map(ser) };
const replies = () => { const out = []; walk(byId.events, (n) => { if (/\bassistant\b/.test(n.className)) out.push(n); }); return out; };
const bubbleOf = (ev) => ev.children.find((c) => c.className === "bubble");
const blockOf = (i) => { let b = null; walk(bubbleOf(replies()[i]), (n) => { if (/\brb-form\b/.test(n.className)) b = n; }); return b; };
const formOf = (i) => { let f = null; walk(blockOf(i), (n) => { if (n.tagName === "form") f = n; }); return f; };
const ctl = (i, label) => { const f = formOf(i); let id = null, inp = null;
  walk(f, (n) => { if (n.tagName === "label" && n._text === label) id = n.htmlFor; });
  walk(f, (n) => { if (n.tagName === "input" && n.id && n.id === id) inp = n; }); return inp || {}; };
const button = (i, cls) => { let b = null; walk(blockOf(i), (n) => { if (n.tagName === "button" && n.className.split(" ").includes(cls)) b = n; }); return b || { onclick: async () => {} }; };
const badgeOf = (n) => { let b = null; walk(n, (k) => { if (/\bwait-badge\b/.test(k.className || "")) b = k.textContent; }); return b; };
const listInfo = () => { const o = []; walk(byId["threads-list"], (n) => {
  if (n.tagName === "h3") o.push(["project", n._text, badgeOf(n)]);
  if (/\btrow\b/.test(n.className)) o.push(["thread", n.dataset.threadId, badgeOf(n)]); }); return o; };
const snap = (i) => ({ block: blockOf(i) ? ser(blockOf(i)) : null,
  values: formOf(i) ? [ctl(i, "morning").checked, ctl(i, "Remote?").checked, ctl(i, "Note").value, ctl(i, "Title <b>x</b>").value] : null,
  answer_posts: posts.filter((p) => /request\/answer$/.test(p.url)).length, model: byTurn("r1").request.status });
const submit = async (i) => { const f = formOf(i); if (f && typeof f.onsubmit === "function") f.onsubmit({ preventDefault() {} }); await tick(); };
// #13112: an owner message's text is its bubble's; its time sits under the bubble.
const ownerTexts = () => { const o = []; walk(byId.events, (n) => { if (/\bowner\b/.test(n.className)) o.push((n.children.find((c) => c.className === "bubble") || n).textContent); }); return o; };
const out = {};
const fails = () => { const o = []; walk(byId.events, (n) => { if (/\bfail\b/.test(n.className || "")) o.push(n.textContent); }); return o; };
const cancels = () => posts.filter((p) => /chat\/cancel\//.test(p.url)).map((p) => p.url);
const lastPost = () => posts[posts.length - 1];
async function fieldsFlow() {
  new Function(code)();
  await tick(); await tick();
  byId["menu-btn"].onclick(); await tick(); byId["threads-back"].onclick();
  out.g2_load = ser(blockOf(0)); out.g10_form = !!blockOf(2);
  // G3 (3): an ordinary owner turn's stream error, first, so nothing before it can differ.
  byId.text.value = "plain"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  let es = sources[sources.length - 1];
  Object.assign(byTurn("T1"), { state: "failed", error: "assistant stopped" }); // #13125: the error re-reads the saved turn
  es.onerror(); await tick(); await tick();
  out.g3_plain = { reply: bubbleOf(replies()[replies().length - 1]).textContent, fails: fails(), cancels: cancels(), status: byId.status.textContent,
    send_disabled: byId.send.disabled, activity: byId.activity.dataset.state };
  let seen = fails().length;
  const newFails = () => { const f = fails().slice(seen); seen = fails().length; return f; };
  // G6: Object.prototype names; constructor and hasOwnProperty left blank. The answer turn completes.
  ctl(1, "Proto field").value = "P"; ctl(1, "ToString field").value = "T";
  await submit(1);
  out.g6 = { post: lastPost(), owner: ownerTexts().slice(-1)[0] };
  es = sources[sources.length - 1];
  byTurn("TA").state = "done";
  es.l.chunk({ data: JSON.stringify({ text: "thanks" }) }); es.l.done({ data: "{}" }); await tick(); await tick();
  out.g6.block = ser(blockOf(1));
  out.g10_list = listInfo(); // the page re-counted after the turn: g1 and g4 open, g3 malformed
  // G3 (2): the stream errors, but the server finished the answer turn.
  ctl(3, "Word").value = "yes"; await submit(3);
  es = sources[sources.length - 1]; byTurn("TA2").state = "done"; byTurn("TA2").reply = "noted";
  es.onerror(); await tick(); await tick();
  out.g3_done = { block: ser(blockOf(3)), fails: newFails(), cancels: cancels(), status: byId.status.textContent, activity: byId.activity.dataset.state };
  // G3 (1): the stream errors on an answer turn the server never claimed; G2's names reach the payload.
  ctl(0, "one").checked = true; ctl(0, "Q field").value = "qv"; ctl(0, "A0 field").value = "av";
  await submit(0);
  out.g2_post = lastPost();
  es = sources[sources.length - 1];
  es.onerror(); await tick(); await tick();
  out.g3_open = { block: ser(blockOf(0)), values: [ctl(0, "one").checked, ctl(0, "Q field").value, ctl(0, "A0 field").value],
    fails: newFails(), cancels: cancels(), list: listInfo(), send_disabled: byId.send.disabled, model: byTurn("g1").request.status };
  // G3: the cancel call itself fails.
  cancelMode = "reject"; const answers = posts.length; await submit(0);
  out.g3_reject = { answered_again: posts.length > answers };
  es = sources[sources.length - 1];
  es.onerror(); await tick(); await tick();
  Object.assign(out.g3_reject, { block: ser(blockOf(0)), fails: newFails() });
  console.log(JSON.stringify(out));
}
// Answer streams lost before or after they opened: what the block, the count and the reply show.
async function streamFlow() {
  new Function(code)();
  await tick(); await tick();
  byId["menu-btn"].onclick(); await tick(); byId["threads-back"].onclick();
  const last = () => bubbleOf(replies()[replies().length - 1]);
  const lastBlock = () => blockOf(replies().length - 1);
  const word = async (i, w) => { ctl(i, "Word").value = w; await submit(i); return sources[sources.length - 1]; };
  const reopen = (id) => { const r = byTurn(id).request; r.status = "open"; delete r.values; delete r.answer_turn; delete r.answered_at; };
  const NEW = { id: "next-one", question: "Next step?", fields: [{ name: "go", label: "Go ahead?", kind: "bool", required: false }] };
  // H1 and H2 (3): a never-opened answer stream; the cancel reply says interrupted; the thread read after it fails.
  let es = await word(0, "one");
  threadReject = true; es.onerror(); await tick(); await tick(); threadReject = false;
  out.h1 = { block: ser(blockOf(0)), value: ctl(0, "Word").value, list: listInfo(), screen: byId.events.textContent, cancels: cancels(), fails: fails() };
  // H2 (1): the stream opened, then dropped; the server still runs the turn, and completes it later.
  es = await word(1, "two"); es.onopen(); es.l.chunk({ data: JSON.stringify({ text: "Boo" }) });
  es.onerror(); await tick(); await tick();
  out.h2_running = { block: ser(blockOf(1)), cancels: cancels(), activity: byId.activity.dataset.state };
  Object.assign(byTurn("TA2"), { state: "done", reply: "Booked for the morning." });
  await button(1, "rq-check").onclick(); await tick(); await tick();
  out.h2_done = { block: ser(blockOf(1)), reply: last().textContent, cancels: cancels(), activity: byId.activity.dataset.state };
  // H2 (2): the stream opened, then dropped; the turn ended failed and the server reopened the request.
  es = await word(2, "three"); es.onopen();
  byTurn("TA3").state = "failed"; reopen("s3");
  es.onerror(); await tick(); await tick();
  out.h2_failed = { block: ser(blockOf(2)), value: ctl(2, "Word").value, cancels: cancels(), list: listInfo(), fails: fails() };
  // H3 (a): a never-opened stream; the cancel reply says done, and the reply raised a new request.
  es = await word(3, "four");
  Object.assign(byTurn("TA4"), { state: "done", reply: fence(NEW), request: Object.assign(copy(NEW), { status: "open" }) });
  es.onerror(); await tick(); await tick();
  out.h3_cancel = { block: ser(blockOf(3)), raised: lastBlock() ? ser(lastBlock()) : null, reply: last().textContent,
    list: listInfo(), cancels: cancels(), fails: fails() };
  // H3 (b): an opened stream drops; the read finds the turn done, and its reply raised a new request.
  es = await word(4, "five"); es.onopen();
  Object.assign(byTurn("TA5"), { state: "done", reply: fence(NEW), request: Object.assign(copy(NEW), { status: "open" }) });
  es.onerror(); await tick(); await tick();
  out.h3_opened = { block: ser(blockOf(4)), raised: lastBlock() ? ser(lastBlock()) : null, reply: last().textContent,
    list: listInfo(), cancels: cancels(), fails: fails() };
  console.log(JSON.stringify(out));
}
(async () => {
  // A wrong page: an open request disables the composer.
  if (BREAK === "busy") code = code.replace("rq.box = replyBlock(", "if (req.status === 'open') $('send').disabled = true; rq.box = replyBlock(");
  if (BREAK === "fence") code = code.replace("const req = storedRequest(turn.request);",
    "const req = storedRequest(turn.request) || (() => { try { return Object.assign(JSON.parse(/```ta-request\\n([\\s\\S]*?)\\n```/.exec(turn.reply)[1]), { status: 'open' }); } catch (e) { return null; } })();");
  // A wrong page: the page-side waiting count takes a request it refuses to render.
  if (BREAK === "count") code = code.replace("storedRequest(x.request) && x.request.status", "x.request && x.request.status");
  out.broke = code.includes("$('send').disabled = true") || code.includes("status: 'open'") || code.includes("x.request && x.request.status");
  if (MODE === "fields") { await fieldsFlow(); return; }
  if (MODE === "stream") { await streamFlow(); return; }
  new Function(code)();
  await tick(); await tick();
  out.load = replies().map((r) => bubbleOf(r).children.map(ser));
  byId["menu-btn"].onclick(); await tick();
  out.list0 = listInfo();
  byId["threads-back"].onclick();
  // P9: open requests block nothing.
  out.p9 = { send_disabled: byId.send.disabled, attach_disabled: byId["attach-btn"].disabled };
  byId.text.value = "hello"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  out.p9.turn_posted = posts.filter((p) => /chat\/turn$/.test(p.url)).map((p) => p.body.text);
  let es = sources[sources.length - 1];
  Object.assign(byTurn("T1"), { state: "done", reply: "ok" });
  es.l.chunk({ data: JSON.stringify({ text: "ok" }) }); es.l.done({ data: "{}" }); await tick(); await tick();
  out.p9.send_after = byId.send.disabled;
  // P5: the page's own required check sends nothing.
  await submit(0); out.p5_empty = snap(0);
  ctl(0, "morning").checked = true; await submit(0); out.p5_title = snap(0);
  ctl(0, "morning").checked = false; ctl(0, "Title <b>x</b>").value = "Plan A"; await submit(0); out.p5_slot = snap(0);
  ctl(0, "Title <b>x</b>").value = "   "; ctl(0, "morning").checked = true; await submit(0); out.p5_blank = snap(0);
  // P4: refusals and a rejected fetch keep the form and the values.
  ctl(0, "Remote?").checked = true; ctl(0, "Note").value = "bring the \"draft\""; ctl(0, "Title <b>x</b>").value = "Plan A";
  answerMode = { status: 409, error: "assistant is busy; answer when its turn ends" }; await submit(0); out.p4_busy = snap(0);
  answerMode = { status: 400, error: "field slot is not one of its choices" }; await submit(0); out.p4_invalid = snap(0);
  answerMode = "reject"; await submit(0); out.p4_reject = snap(0);
  // P3: success.
  answerMode = null; const before = sources.length; await submit(0);
  out.p3 = snap(0);
  out.p3.post = posts[posts.length - 1];
  out.p3.owner_last = ownerTexts().slice(-1)[0];
  out.p3.streams = sources.slice(before).map((s) => s.url);
  out.p3.send_disabled = byId.send.disabled;
  out.p3.list = listInfo();
  // P8: the answer turn fails; the server reopens the request.
  es = sources[sources.length - 1];
  if (byTurn("TA")) byTurn("TA").state = "failed";
  byTurn("r1").request = Object.assign(copy(R1), { status: "open" });
  es.l.failure({ data: JSON.stringify({ error: "ask daemon busy" }) }); es.l.done({ data: "{}" }); await tick(); await tick();
  out.p8 = snap(0); out.p8.list = listInfo(); out.p8.send_disabled = byId.send.disabled;
  // P6: dismiss r7, refused then accepted.
  const thread = byId.events.children[byId.events.children.length - 1];
  dismissMode = { status: 409, error: "request is dismissed, not open" }; await button(6, "rq-dismiss").onclick(); await tick();
  out.p6_refused = snap(6);
  dismissMode = null; const evs = thread.children.length; await button(6, "rq-dismiss").onclick(); await tick();
  out.p6 = snap(6); out.p6.post = posts[posts.length - 1]; out.p6.added = thread.children.length - evs; out.p6.list = listInfo();
  // P10: a new request arrives on a streamed turn.
  byId.text.value = "next"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  es = sources[sources.length - 1];
  const NEW = { id: "new-one", question: "Ship it?", fields: [copy(REMOTE)] };
  Object.assign(byTurn("T2") || {}, { state: "done", reply: fence(NEW), request: Object.assign(copy(NEW), { status: "open" }) });
  es.l.chunk({ data: JSON.stringify({ text: fence(NEW) }) }); es.l.done({ data: "{}" }); await tick(); await tick();
  out.arrive = { last: bubbleOf(replies()[replies().length - 1]).children.map(ser), list: listInfo() };
  const ids = []; walk(byId.events, (n) => { if (n.id) ids.push(n.id); });
  out.ids = ids;
  let markup = 0; walk(byId.events, (n) => { if (["script", "b", "i"].includes(n.tagName)) markup++; });
  out.markup = markup; out.inner_html_writes = innerHTMLWrites;
  console.log(JSON.stringify(out));
})();
"""


def run(brk: str = "", mode: str = "") -> dict[str, Any]:
    """Run the page under the stand-in DOM; ``brk`` names a throwaway code break, ``mode`` a fixture set."""
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(HARNESS, encoding="utf-8")
        proc = subprocess.run(["node", str(script), str(PAGE), brk, mode], capture_output=True, text=True, timeout=30, check=False)
    assert proc.returncode == 0, proc.stderr
    return json.loads(proc.stdout.strip().splitlines()[-1])


def nodes(tree: Any) -> Iterator[dict[str, Any]]:
    """Every element in a serialized tree, depth first."""
    if isinstance(tree, list):
        for x in tree:
            yield from nodes(x)
    elif isinstance(tree, dict):
        yield tree
        yield from nodes(tree["kids"])


def has_cls(n: dict[str, Any], cls: str) -> bool:
    return cls in (n.get("cls") or "").split()


def blocks(bubble: list[Any]) -> list[tuple[str, str]]:
    """The bubble's top-level children: (kind, label) for a block, (tag, "") otherwise."""
    out = []
    for k in bubble:
        if isinstance(k, dict) and has_cls(k, "rblock"):
            out.append((k["cls"].split()[1], k["kids"][0]["kids"][0]["own"]))
        elif isinstance(k, dict):
            out.append((k["tag"], ""))
    return out


def form_view(block: dict[str, Any]) -> dict[str, Any]:
    """What a form block shows: question, labelled inputs, buttons, note."""
    ns = list(nodes(block))
    labels = {n["for"]: n["text"] for n in ns if n["tag"] == "label"}
    legends = [n["text"] for n in ns if n["tag"] == "legend"]
    inputs = [(n["type"], labels.get(n["id"]), n["required"]) for n in ns if n["tag"] == "input"]
    buttons = [(n["type"], n["text"]) for n in ns if n["tag"] == "button" and not has_cls(n, "rb-wrap")]
    question = [n["text"] for n in ns if has_cls(n, "rq-question")]
    note = [n["text"] for n in ns if has_cls(n, "rq-note") and not n["hidden"]]
    return {"state": block["state"], "question": question, "legends": legends, "inputs": inputs,
            "buttons": buttons, "note": note, "forms": sum(1 for n in ns if n["tag"] == "form"), "text": block["text"]}


R1_QUESTION = "Which slot suits the review?\n<script>alert(1)</script>"
OPEN_INPUTS = [("radio", "morning", True), ("radio", "after <i>noon</i>", True), ("checkbox", "Remote? (required)", False),
               ("text", "Note", False), ("text", "Title <b>x</b> (required)", True)]
FILLED = [True, True, 'bring the "draft"', "Plan A"]


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class RequestFormTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.got = run()

    def form(self, turn: int) -> dict[str, Any]:
        bubble = self.got["load"][turn]
        found = [k for k in bubble if isinstance(k, dict) and has_cls(k, "rb-form")]
        self.assertEqual(len(found), 1, blocks(bubble))
        return form_view(found[0])

    def test_p1_a_stored_request_is_one_form_block_in_place_of_its_fence(self) -> None:
        self.assertEqual(blocks(self.got["load"][0]), [("p", ""), ("rb-form", "request")])
        # The prose before the fence renders exactly as on a turn with no request (r4).
        self.assertEqual(self.got["load"][0][0], self.got["load"][3][0])
        self.assertEqual(self.got["load"][0][0]["text"].strip(), "Please pick.")
        f = self.form(0)
        self.assertEqual((f["state"], f["question"], f["forms"]), ("open", [R1_QUESTION], 1))
        self.assertEqual(f["legends"], ["Slot (required)"])
        self.assertEqual(f["inputs"], OPEN_INPUTS)
        self.assertEqual(f["buttons"], [("submit", "Send answer"), ("button", "Dismiss")])
        self.assertEqual(f["note"], [])

    def test_p2_a_fence_with_no_stored_request_is_a_code_block_and_no_form(self) -> None:
        bubble = self.got["load"][3]
        self.assertEqual(blocks(bubble), [("p", ""), ("rb-code", "ta-request")])
        self.assertFalse([n for n in nodes(bubble) if n["tag"] in ("form", "input")])

    def test_p2_the_form_is_never_built_from_the_reply_fence(self) -> None:
        broken = run("fence")
        self.assertTrue(broken["broke"])
        self.assertNotEqual(blocks(broken["load"][3]), [("p", ""), ("rb-code", "ta-request")])

    def test_p3_an_answer_posts_the_values_shows_them_read_only_and_streams_the_answer_turn(self) -> None:
        p3 = self.got["p3"]
        self.assertEqual(p3["post"], {"url": "/api/assistants/uat/threads/thr_" + "a" * 16 + "/turns/r1/request/answer",
                                      "body": {"id": "pick-slot", "values": {"slot": "morning", "remote": True,
                                                                             "note": 'bring the "draft"', "title": "Plan A"}}})
        f = form_view(p3["block"])
        self.assertEqual((f["state"], f["forms"], f["inputs"], f["buttons"]), ("answered", 0, [], []))
        self.assertEqual(f["question"], [R1_QUESTION])
        for shown in ("Answered", "Slot", "morning", "Remote?", "Yes", 'bring the "draft"', "Plan A"):
            self.assertIn(shown, f["text"])
        self.assertEqual(p3["owner_last"], 'Answer to request pick-slot:\nslot: "morning"\nremote: true\n'
                                           'note: "bring the \\"draft\\""\ntitle: "Plan A"')
        self.assertEqual(p3["streams"], ["/api/assistants/uat/chat/stream/TA"])
        self.assertTrue(p3["send_disabled"], "the answer turn streams like any owner turn")

    def assert_still_open(self, snap: dict[str, Any], reason: str, posts: int) -> None:
        f = form_view(snap["block"])
        self.assertEqual((f["state"], f["forms"], f["buttons"]), ("open", 1, [("submit", "Send answer"), ("button", "Dismiss")]))
        self.assertEqual(snap["values"], FILLED)
        self.assertEqual(len(f["note"]), 1)
        self.assertIn(reason, f["note"][0])
        self.assertNotIn("answered", f["text"].lower())
        self.assertFalse([n for n in nodes(snap["block"]) if n["tag"] == "button" and n["disabled"]])
        self.assertEqual((snap["answer_posts"], snap["model"]), (posts, "open"))

    def test_p4_a_busy_refusal_keeps_the_form_and_shows_the_reason(self) -> None:
        self.assert_still_open(self.got["p4_busy"], "assistant is busy; answer when its turn ends", 1)

    def test_p4_an_invalid_values_refusal_keeps_the_form_and_shows_the_reason(self) -> None:
        self.assert_still_open(self.got["p4_invalid"], "field slot is not one of its choices", 2)

    def test_p4_a_rejected_fetch_keeps_the_form_and_shows_the_error(self) -> None:
        self.assert_still_open(self.got["p4_reject"], "Failed to fetch", 3)

    def test_p5_a_missing_required_field_is_named_and_nothing_is_sent(self) -> None:
        for key, field in (("p5_empty", "Slot"), ("p5_title", "Title <b>x</b>"), ("p5_slot", "Slot"), ("p5_blank", "Title <b>x</b>")):
            snap = self.got[key]
            f = form_view(snap["block"])
            self.assertEqual(snap["answer_posts"], 0, key)
            self.assertEqual(f["note"], [field + " is required"], key)
            self.assertEqual(f["state"], "open", key)
        # The server stays the authority: once the page's check passes, the request is sent.
        self.assertEqual(self.got["p4_busy"]["answer_posts"], 1)

    def test_p6_dismiss_refused_keeps_the_form_then_dismissed_shows_no_controls_and_adds_no_turn(self) -> None:
        refused = form_view(self.got["p6_refused"]["block"])
        self.assertEqual((refused["state"], refused["forms"]), ("open", 1))
        self.assertIn("request is dismissed, not open", refused["note"][0])
        p6 = self.got["p6"]
        self.assertEqual(p6["post"], {"url": "/api/assistants/uat/threads/thr_" + "a" * 16 + "/turns/r7/request/dismiss",
                                      "body": {"id": "pick-slot"}})
        f = form_view(p6["block"])
        self.assertEqual((f["state"], f["forms"], f["inputs"], f["buttons"], p6["added"]), ("dismissed", 0, [], [], 0))
        self.assertIn("Dismissed", f["text"])

    def test_p7_each_stored_status_renders_after_a_reload(self) -> None:
        self.assertEqual(self.form(0)["state"], "open")
        answered = self.form(1)
        self.assertEqual((answered["state"], answered["forms"], answered["inputs"], answered["buttons"]), ("answered", 0, [], []))
        for shown in ("morning", "Yes", "Plan <b>B</b>", "Note"):
            self.assertIn(shown, answered["text"])
        dismissed = self.form(2)
        self.assertEqual((dismissed["state"], dismissed["forms"], dismissed["buttons"]), ("dismissed", 0, []))

    def test_p8_a_failed_answer_turn_returns_the_block_to_the_open_form(self) -> None:
        p8 = self.got["p8"]
        f = form_view(p8["block"])
        self.assertEqual((f["state"], f["forms"], f["buttons"]), ("open", 1, [("submit", "Send answer"), ("button", "Dismiss")]))
        self.assertEqual(p8["values"], FILLED)  # the owner's values come back with the form
        self.assertFalse(p8["send_disabled"])

    def test_p9_an_open_request_blocks_no_composer(self) -> None:
        p9 = self.got["p9"]
        self.assertEqual((p9["send_disabled"], p9["attach_disabled"], p9["turn_posted"], p9["send_after"]), (False, False, ["hello"], False))

    def test_p9_the_check_fails_when_requests_block_the_composer(self) -> None:
        broken = run("busy")
        self.assertTrue(broken["broke"])
        self.assertTrue(broken["p9"]["send_disabled"])

    def test_p10_waiting_counts_per_thread_and_project_follow_every_change(self) -> None:
        a, b, c = ("thr_" + x * 16 for x in "abc")

        def counts(n_a: int) -> list[list[Any]]:
            alpha = n_a + 1
            return [["project", "alpha", f"{alpha} waiting"], ["thread", a, f"{n_a} waiting" if n_a else None],
                    ["thread", b, "1 waiting"], ["project", "beta", None], ["thread", c, None]]

        self.assertEqual(self.got["list0"], counts(2))
        self.assertEqual(self.got["p3"]["list"], counts(1))  # answered
        self.assertEqual(self.got["p8"]["list"], counts(2))  # reopened
        self.assertEqual(self.got["p6"]["list"], counts(1))  # dismissed
        self.assertEqual(self.got["arrive"]["list"], counts(2))  # a new request
        self.assertEqual(blocks(self.got["arrive"]["last"]), [("p", ""), ("rb-form", "request")])

    def test_p11_server_strings_are_text_ids_are_checked_and_unique(self) -> None:
        self.assertEqual((self.got["markup"], self.got["inner_html_writes"]), (0, 0))
        for turn in (4, 5):  # a field name or a request id outside the pattern: no form
            bubble = self.got["load"][turn]
            self.assertEqual(blocks(bubble), [("p", ""), ("rb-code", "ta-request")], turn)
        ids = self.got["ids"]
        self.assertEqual(len(ids), len(set(ids)), ids)
        self.assertGreaterEqual(len(ids), 2 * len(OPEN_INPUTS))  # r1 and r7 reuse one request id
        for i in ids:
            self.assertRegex(i, r"^[A-Za-z0-9_-]+$")
        page = PAGE.read_text(encoding="utf-8")
        script = page[page.rindex("<script>"):page.rindex("</script>")]
        self.assertIsNone(re.search(r"\.(innerHTML|outerHTML|insertAdjacentHTML)\b|document\.write", script))

    def test_p12_every_input_has_a_label_and_the_form_submits_natively(self) -> None:
        block = [k for k in self.got["load"][0] if isinstance(k, dict) and has_cls(k, "rb-form")][0]
        ns = list(nodes(block))
        labels = {n["for"] for n in ns if n["tag"] == "label"}
        inputs = [n for n in ns if n["tag"] == "input"]
        self.assertTrue(inputs)
        self.assertTrue(all(n["id"] and n["id"] in labels for n in inputs), inputs)
        form = [n for n in ns if n["tag"] == "form"][0]
        question = [n for n in ns if has_cls(n, "rq-question")][0]
        self.assertEqual(form["labelledby"], question["id"])
        self.assertIn(("button", "submit"), [(n["tag"], n["type"]) for n in nodes(form)])
        self.assertFalse([n for n in ns if n["tabindex"] is not None and n["tabindex"].startswith("-")])
        radios = [n for n in inputs if n["type"] == "radio"]
        self.assertEqual(len({n["name"] for n in radios}), 1)


A = "thr_" + "a" * 16
ANSWER_URL = "/api/assistants/uat/threads/" + A + "/turns/{}/request/answer"
CANCEL_URL = "/api/assistants/uat/chat/cancel/{}"


def answered_values(block: dict[str, Any]) -> dict[str, str]:
    """The answered view's label -> shown value pairs."""
    dl = [n for n in nodes(block) if n["tag"] == "dl"]
    if not dl:
        return {}
    kids = dl[0]["kids"]
    return {kids[i]["text"]: kids[i + 1]["text"] for i in range(0, len(kids), 2)}


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class FieldNameAndLostStreamTests(unittest.TestCase):
    """Field names that collide with element ids or Object.prototype, and answer streams lost mid-turn."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.got = run(mode="fields")

    def test_g2_field_names_never_repeat_an_id_and_every_input_has_its_own_label(self) -> None:
        ns = list(nodes(self.got["g2_load"]))
        ids = [n["id"] for n in ns if n["id"]]
        self.assertEqual(len(ids), len(set(ids)), ids)
        labels = [n["for"] for n in ns if n["tag"] == "label"]
        inputs = [n for n in ns if n["tag"] == "input"]
        self.assertEqual(len(inputs), 4)  # q, a's two choices, a-0
        for n in inputs:
            self.assertTrue(n["id"])
            self.assertEqual(labels.count(n["id"]), 1, n)
        # The names still reach the server unchanged.
        self.assertEqual(self.got["g2_post"], {"url": ANSWER_URL.format("g1"),
                                               "body": {"id": "ids", "values": {"q": "qv", "a": "one", "a-0": "av"}}})

    def test_g6_object_prototype_names_are_plain_fields(self) -> None:
        g6 = self.got["g6"]
        self.assertEqual(g6["post"], {"url": ANSWER_URL.format("g2"), "body": {"id": "proto", "values": {
            "constructor": None, "__proto__": "P", "toString": "T", "hasOwnProperty": None}}})
        self.assertEqual(g6["owner"], 'Answer to request proto:\nconstructor: null\n__proto__: "P"\ntoString: "T"\nhasOwnProperty: null')

    def test_g6_the_answered_view_shows_only_stored_values(self) -> None:
        block = self.got["g6"]["block"]
        f = form_view(block)
        self.assertEqual(f["state"], "answered")
        self.assertNotIn("native code", f["text"])
        self.assertEqual(answered_values(block), {"Constructor field": "(left blank)", "Proto field": "P",
                                                  "ToString field": "T", "Own field": "(left blank)"})

    def test_g3_a_lost_stream_on_an_unclaimed_answer_turn_reopens_the_form(self) -> None:
        g = self.got["g3_open"]
        f = form_view(g["block"])
        self.assertEqual((f["state"], f["forms"], f["buttons"]), ("open", 1, [("submit", "Send answer"), ("button", "Dismiss")]))
        self.assertIn(CANCEL_URL.format("TA3"), g["cancels"])
        self.assertNotIn("answered", f["text"].lower())
        self.assertEqual(g["values"], [True, "qv", "av"])  # the owner's values, ready to resend
        self.assertEqual(g["model"], "open")
        self.assertIn(["thread", A, "1 waiting"], g["list"])
        self.assertEqual(g["fails"], ["failed: stream closed early"])  # the turn failed; its request is open again
        self.assertFalse(g["send_disabled"])

    def test_g3_a_lost_stream_on_a_completed_answer_turn_shows_the_stored_state(self) -> None:
        g = self.got["g3_done"]
        f = form_view(g["block"])
        self.assertEqual((f["state"], f["forms"]), ("answered", 0))
        self.assertEqual(g["fails"], [])  # not failed and answered at once
        self.assertEqual(g["cancels"], [CANCEL_URL.format("TA2")])
        self.assertIn("Answered", f["text"])
        self.assertEqual(answered_values(g["block"]), {"Word": "yes"})
        self.assertNotEqual(g["activity"], "failed")
        self.assertNotIn("failed", g["status"])

    def test_g3_a_failed_cancel_is_said_and_the_answer_is_not_shown_delivered(self) -> None:
        f = form_view(self.got["g3_reject"]["block"])
        self.assertNotEqual(f["state"], "answered")
        self.assertTrue(self.got["g3_reject"]["answered_again"])
        self.assertEqual(self.got["g3_reject"]["fails"], ["failed: stream closed early"])
        self.assertNotIn("Answered", f["text"])
        self.assertIn("Not confirmed", f["text"])
        self.assertIn("stopping its turn failed (Failed to fetch)", f["text"])

    def test_g3_an_ordinary_turn_stream_error_shows_its_saved_state_and_cancels_nothing(self) -> None:
        # #13125: a typed turn's lost stream reads the saved turn (here failed) instead of calling it failed itself.
        g = self.got["g3_plain"]
        self.assertIn("failed: assistant stopped", g["reply"])
        self.assertEqual((g["cancels"], g["fails"], g["status"], g["send_disabled"], g["activity"]),
                         ([], [], "turn T1 failed", False, "failed"))

    def test_g10_the_page_count_skips_a_request_it_cannot_render(self) -> None:
        self.assertFalse(self.got["g10_form"])  # g3's malformed request shows no form
        self.assertIn(["thread", A, "2 waiting"], self.got["g10_list"])  # the old server counted it: 3

    def test_g10_the_check_fails_when_the_page_counts_an_unrendered_request(self) -> None:
        broken = run("count", "fields")
        self.assertTrue(broken["broke"])
        self.assertIn(["thread", A, "3 waiting"], broken["g10_list"])


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class LostAnswerStreamTests(unittest.TestCase):
    """An answer turn's stream lost before or after it opened: no cancel of a live ask, and the true state shown."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.got = run(mode="stream")

    def test_h1_an_interrupted_cancel_reply_reopens_the_form_and_count_with_no_read(self) -> None:
        at_read = self.got["h1_at_read"]  # the page's state when it asks for the thread, before any read lands
        self.assertEqual(at_read["block"]["state"], "open")
        self.assertIn(["thread", A, "5 waiting"], at_read["list"])
        g = self.got["h1"]  # that read failed
        f = form_view(g["block"])
        self.assertEqual((f["state"], f["forms"], f["buttons"]), ("open", 1, [("submit", "Send answer"), ("button", "Dismiss")]))
        self.assertEqual(g["value"], "one")
        self.assertIn(["thread", A, "5 waiting"], g["list"])
        self.assertNotIn("Answered", g["screen"])
        self.assertEqual(g["fails"], ["failed: stream closed early"])

    def test_h2_1_an_opened_answer_stream_is_never_cancelled_and_resolves_on_check_again(self) -> None:
        g = self.got["h2_running"]
        self.assertNotIn(CANCEL_URL.format("TA2"), g["cancels"])
        f = form_view(g["block"])
        self.assertEqual((f["state"], f["forms"], f["buttons"]), ("unconfirmed", 0, [("button", "Check again")]))
        self.assertIn("Not confirmed", f["text"])
        self.assertNotIn("Answered", f["text"])
        d = self.got["h2_done"]
        self.assertNotIn(CANCEL_URL.format("TA2"), d["cancels"])
        f = form_view(d["block"])
        self.assertEqual((f["state"], f["forms"], f["buttons"]), ("answered", 0, []))
        self.assertIn("Answered", f["text"])
        self.assertNotIn("Not confirmed", f["text"])
        self.assertEqual(answered_values(d["block"]), {"Word": "two"})
        self.assertIn("Booked for the morning.", d["reply"])
        self.assertEqual(d["activity"], "finished")

    def test_h2_2_an_opened_answer_stream_whose_turn_failed_reopens_the_form(self) -> None:
        g = self.got["h2_failed"]
        self.assertNotIn(CANCEL_URL.format("TA3"), g["cancels"])
        f = form_view(g["block"])
        self.assertEqual((f["state"], f["forms"], f["buttons"]), ("open", 1, [("submit", "Send answer"), ("button", "Dismiss")]))
        self.assertEqual(g["value"], "three")
        self.assertIn(["thread", A, "4 waiting"], g["list"])
        self.assertEqual(g["fails"][-1], "failed: stream closed early")

    def test_h2_3_a_never_opened_answer_stream_is_still_cancelled(self) -> None:
        self.assertEqual(self.got["h1"]["cancels"], [CANCEL_URL.format("TA")])  # passes at fd45c13446 too

    def test_h3_a_done_cancel_reply_renders_the_reply_and_its_new_request(self) -> None:
        g = self.got["h3_cancel"]
        self.assertIn(CANCEL_URL.format("TA4"), g["cancels"])
        self.assertEqual(form_view(g["block"])["state"], "answered")
        self.assertIn("Please pick.", g["reply"])
        self.assertIsNotNone(g["raised"])
        f = form_view(g["raised"])
        self.assertEqual((f["state"], f["question"], f["forms"]), ("open", ["Next step?"], 1))
        self.assertIn(["thread", A, "4 waiting"], g["list"])
        self.assertEqual(g["fails"], self.got["h2_failed"]["fails"])  # no failure note for a completed turn

    def test_h3_an_opened_stream_read_as_done_renders_the_reply_and_its_new_request(self) -> None:
        g = self.got["h3_opened"]
        self.assertNotIn(CANCEL_URL.format("TA5"), g["cancels"])
        f = form_view(g["block"])
        self.assertEqual(f["state"], "answered")
        self.assertNotIn("Not confirmed", f["text"])
        self.assertIn("Please pick.", g["reply"])
        self.assertIsNotNone(g["raised"])
        self.assertEqual(form_view(g["raised"])["question"], ["Next step?"])
        self.assertIn(["thread", A, "4 waiting"], g["list"])
        self.assertEqual(g["fails"], self.got["h2_failed"]["fails"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
