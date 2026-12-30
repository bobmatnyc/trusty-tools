// #13300: the Architect side panel page (P2).
// Why: the owner talks to the live Architect from a side panel; the worker carries every request over the
//   paired native port (panel_link.js), so this page holds no secret and drives no browser API.
// What: renders the threads and messages the worker stores under KEY, re-rendering on storage.onChanged; sends
//   `panel_thread`, `panel_send`, `panel_status`, `panel_select` and `panel_read` to the worker. This page never
//   writes KEY itself (#13420). Every POLL_MS, only while this page is open, status is polled and the waits advance.
//   All text goes through textContent; the page builds no markup from data.
// Test: tests/js/architect_panel.test.mjs, tests/extension/test_architect_panel.mjs (layout, in Chromium).
const KEY = "architect_panel", POLL_MS = 15000, NEAR_END_PX = 48;
const $ = id => document.getElementById(id);
// One entry per offline state the worker reports; `send` says whether the composer may send.
const STATES = {
  disconnected:{label:"Not connected", send:false,
    detail:"The Trusty Browser native host is not connected. Open the extension popup and click Connect."},
  unconfigured:{label:"Panel not configured", send:false,
    detail:"The Trusty Browser service answers, but the Architect panel is not configured on this machine."},
  architect_down:{label:"Architect not running", send:true,
    detail:"Messages wait in the Architect inbox until its session starts."},
  architect_unknown:{label:"Architect status unknown", send:true,
    detail:"The service cannot tell whether the Architect session is running."},
  online:{label:"Architect online", send:true, detail:"Messages reach the live Architect session."},
};
const wellFormed = data => !!data && Array.isArray(data.threads) && Array.isArray(data.seen);
let data = {threads:[], seen:[]}, selected = null, state = "disconnected", busy = false;
// #13420: `shown` is the thread and messages on screen, `following` whether the reader is at or near the end,
//   `waits` the elements whose figure advances.
//   `listTop` the last scroll position the panel knows.
let shown = "", shownThread = null, following = true, waits = [], listTop = 0;

function node(tag, className, text) {
  const el = document.createElement(tag);
  if (className) el.className = className;
  if (text !== undefined) el.textContent = String(text);
  return el;
}
const current = () => data.threads.find(t => t.id === selected) ?? null;
// The line above each message: who wrote it, its state and its task id.
function metaText(m) {
  if (m.role === "architect") return "Architect · task " + m.task_id;
  if (m.state === "sent") return "You · sent · task " + m.task_id;
  if (m.state === "answered") return "You · answered · task " + m.task_id;
  if (m.state === "failed") return "You · failed: " + m.error;
  return "You · sending…";
}
// #13420: how long an unanswered message has waited. It says nothing about receipt, which the panel cannot know.
function waitText(at) {
  const min = Math.floor((Date.now() - at) / 60000), hours = Math.floor(min / 60);
  const wait = min < 1 ? "under 1 min" : min < 60 ? min + " min" : hours < 24 ? hours + " h " + min % 60 + " min"
    : Math.floor(hours / 24) + " d " + hours % 24 + " h";
  return " · no reply yet, waiting " + wait;
}
function renderWaits() {
  for (const {el, at} of waits) el.textContent = waitText(at);
}
function renderComposer() {
  const allowed = STATES[state]?.send === true;
  $("text").disabled = !allowed;
  $("send").disabled = busy || !allowed;
}
function renderStatus() {
  const s = STATES[state] ?? STATES.disconnected;
  readScroll();
  const box = $("status"), height = $("scroller").clientHeight;
  box.className = "status " + (STATES[state] ? state : "disconnected");
  box.replaceChildren(node("strong", "", s.label), node("span", "", s.detail));
  renderComposer();
  // A taller status box shortens the list; a poll that changes nothing must not move the reader.
  if ($("scroller").clientHeight !== height) follow();
}
function messageItem(m) {
  const li = node("li", "message " + (m.role === "architect" ? "architect" : "owner") + (m.state === "failed" ? " failed" : ""));
  const meta = node("div", "meta", metaText(m));
  if (m.role === "owner" && m.state === "sent" && Number.isFinite(m.at)) {
    const el = node("span", "wait", waitText(m.at));
    el.ariaLive = "off"; // The list is a live region; an advancing figure is not news.
    meta.append(el);
    waits.push({el, at:m.at});
  }
  li.append(meta, node("div", "body", m.text));
  return li;
}
// Why: a new reply must be on screen for a reader at the end, and must not move one who scrolled up (#13420).
// What: rebuilds the list only when the open thread or its messages changed. Opening a thread starts from its
//   latest message. `block:"nearest"` shows the end of a short message and the start of one taller than the list.
// Test: `a new reply scrolls into view when the list is at the bottom`, `opening a thread shows its latest message
//   and follows it`.
function renderMessages(thread) {
  const messages = thread?.messages ?? [], next = JSON.stringify([selected, messages]);
  if (next === shown) return;
  shown = next;
  readScroll();
  waits = [];
  $("messages").replaceChildren(...messages.map(messageItem));
  if (shownThread !== selected) {
    shownThread = selected;
    following = true;
    $("scroller").scrollTop = 0;
  }
  follow();
}
function follow() {
  if (!following) return;
  $("messages").lastElementChild?.scrollIntoView({block:"nearest"});
  listTop = $("scroller").scrollTop;
  setFollowing();
}
// Why: only the reader may end `following`. A scroll event arrives a frame late, after the list may have shrunk, and
//   Chromium also moves the list to hold its place when a new width rewraps the text (#13420).
// What: a position the panel already knows is its own scroll, not the reader's. The browser holds the place only of
//   a reader who is not following. Read before each change too, so a scroll whose event is still due counts.
// Test: `a reader who has not scrolled keeps following when the list changes size`, `a scroll up beside a new reply
//   is the reader's`.
function readScroll() {
  // A zoom rounds the position by a fraction of a pixel. `listTop` stays, so a slow scroll adds up and counts.
  if (Math.abs($("scroller").scrollTop - listTop) < 1) return;
  listTop = $("scroller").scrollTop;
  setFollowing();
}
function setFollowing() {
  const {scrollHeight, scrollTop, clientHeight, style} = $("scroller");
  following = scrollHeight - scrollTop - clientHeight <= NEAR_END_PX;
  style.overflowAnchor = following ? "none" : "auto";
}
// The waits can rewrap and change the list's height; a follower keeps the same distance from its end, and the
//   browser holds the place of any other reader. Test: `a refresh that changes the height of the list keeps the
//   reader's place`.
function refreshWaits() {
  readScroll();
  const list = $("scroller"), {scrollTop, scrollHeight} = list;
  renderWaits();
  if (!following) return;
  list.scrollTop = scrollTop + list.scrollHeight - scrollHeight;
  listTop = list.scrollTop;
}
// Tells the worker the open thread's unread reply is on screen; a hidden panel has shown it to nobody.
function markRead() {
  const thread = current();
  if (!thread?.unread || document.hidden) return;
  // A lost message leaves the mark stored; the next render or reopen sends it again.
  chrome.runtime.sendMessage({type:"panel_read", thread:thread.id, reply_id:thread.unread}).catch(() => {});
}
function open(id) {
  selected = id;
  render();
  // If this is lost the panel only reopens on the earlier selection.
  chrome.runtime.sendMessage({type:"panel_select", thread:id}).catch(() => {});
}
function render() {
  if (!current()) selected = (data.threads.find(t => t.id === data.selected) ?? data.threads[0])?.id ?? null;
  $("threads").replaceChildren(...data.threads.map(t => {
    const button = node("button", t.id === selected ? "thread secondary selected" : "thread secondary", t.title);
    if (t.unread && t.id !== selected) button.append(node("span", "unread", " · new reply"));
    button.addEventListener("click", () => open(t.id));
    const li = node("li");
    li.append(button);
    return li;
  }));
  const thread = current();
  $("empty").hidden = !!thread;
  renderMessages(thread);
  renderComposer();
  markRead();
}
async function load() {
  const {[KEY]:stored} = await chrome.storage.local.get(KEY);
  data = wellFormed(stored) ? stored : {threads:[], seen:[]};
  render();
}
chrome.storage.onChanged.addListener((changes, area) => {
  if (area !== "local" || !changes[KEY]) return;
  data = wellFormed(changes[KEY].newValue) ? changes[KEY].newValue : {threads:[], seen:[]};
  render();
});
document.addEventListener("visibilitychange", markRead);
$("scroller").addEventListener("scroll", readScroll);
// A list that grew has clamped its position; read it before a second change, which can precede the scroll event.
new ResizeObserver(readScroll).observe($("scroller"));
async function poll() {
  try {
    const reply = await chrome.runtime.sendMessage({type:"panel_status"});
    state = reply?.ok === true && Object.hasOwn(STATES, reply.state) ? reply.state : "disconnected";
  } catch { state = "disconnected"; }
  renderStatus();
}
async function newThread() {
  const reply = await chrome.runtime.sendMessage({type:"panel_thread"});
  if (reply?.ok !== true) throw new Error(reply?.error || "Could not create a thread");
  selected = reply.thread;
  await load();
}
$("new-thread").addEventListener("click", () => {
  newThread().catch(error => { $("notice").textContent = error.message; });
});
$("composer").addEventListener("submit", event => {
  event.preventDefault();
  const text = $("text").value;
  if (!text.trim() || busy) return;
  busy = true;
  $("notice").textContent = "";
  renderComposer();
  void (async () => {
    try {
      if (!current()) await newThread();
      $("text").value = "";
      const reply = await chrome.runtime.sendMessage({type:"panel_send", thread:selected, text});
      // A send the worker refused before storing it keeps its text; a stored one shows its error inline.
      if (reply?.ok !== true && !reply?.key) {
        $("text").value = text;
        $("notice").textContent = "Not sent: " + (reply?.error || "no answer from the extension");
      }
    } catch (error) {
      $("text").value = text;
      $("notice").textContent = "Not sent: " + error.message;
    } finally {
      busy = false;
      renderComposer();
    }
  })();
});
void load();
void poll();
setInterval(() => { refreshWaits(); void poll(); }, POLL_MS);
