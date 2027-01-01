// #13300: the Architect side panel page (P2).
// Why: the owner talks to the live Architect from a side panel; the worker carries every request over the
//   paired native port (panel_link.js), so this page holds no secret and drives no browser API.
// What: renders the threads and messages the worker stores under KEY, re-rendering on storage.onChanged; sends
//   `panel_thread`, `panel_send`, `panel_status`, `panel_select` and `panel_read` to the worker. This page never
//   writes KEY itself (#13420). Every POLL_MS, only while this page is open, status is polled and the waits advance.
//   All text goes through textContent; the page builds no markup from data. The history covers the chat while it is open.
// Test: tests/js/architect_panel.test.mjs, tests/extension/test_architect_panel.mjs (layout, in Chromium).
const KEY = "architect_panel", POLL_MS = 15000, NEAR_END_PX = 48, MAX_ROWS = 8;
const $ = id => document.getElementById(id);
// One entry per offline state the worker reports; `send` says whether the composer may send.
const STATES = {
  disconnected:{label:"Browser disconnected", send:false,
    detail:"Open Trusty Browser and select Connect."},
  unconfigured:{label:"Panel not ready", send:false, // No configuration, or saved panel state the service cannot read (src/panel.rs).
    detail:"Check the Architect panel setup on this machine."},
  architect_down:{label:"Architect not running", send:true,
    detail:"Send now; messages queue until it starts."},
  architect_unknown:{label:"Architect status unknown", send:true,
    detail:"Send now; messages queue in its inbox."},
  online:{label:"Architect online", send:true, detail:"The Architect session is running. Messages go to its inbox."},
};
// The refusals that prove a message was not delivered. Any other error (Timeout, NotConnected, SendFailed, a worker that
//   stopped) can follow a delivery: the broker appends the inbox row before it answers (src/panel_send.rs).
const REFUSED = new Map([
  ["PanelNotConfigured", "The Architect panel is not configured on this machine."],
  ["PanelStateUnavailable", "The service could not read or save its panel state."],
  ["PanelInboxUnavailable", "The service could not write to the Architect inbox."],
  ["PanelTaskIdsExhausted", "The service has no task id left for a new chat."],
  ["InvalidRequest", "The text is too long or holds characters that cannot be sent."],
  ["UnknownThread", "This chat is no longer stored."],
  ["PageChanged", "The page or its frames changed. Check what is shown, then send again."], // #14813
]);
const UNCONFIRMED = "No confirmation came back, so this message may have reached the Architect. Check before you send it again.";
const failText = error => REFUSED.has(error) ? "Not sent. " + REFUSED.get(error) : UNCONFIRMED;
const wellFormed = data => !!data && Array.isArray(data.threads) && Array.isArray(data.seen);
let data = {threads:[], seen:[]}, selected = null, state = "disconnected", busy = false;
// #13420: `shown` is the thread and messages on screen, `following` whether the reader is at or near the end,
//   `waits` the elements whose figure advances.
//   `listTop` the last scroll position the panel knows.
let shown = "", shownThread = null, following = true, waits = [], listTop = 0;
let shownKeys = [], shownState = null, shownThreads = "", historyOpen = false;
// The composer holds the text and the notice of the chat `composing`; `drafts` holds those of every other chat, in this
//   page only. The key null is the chat not made yet; `creating` is true while a send makes it.
const drafts = new Map();
let composing = null, note = "", creating = false;

function node(tag, className, text) {
  const el = document.createElement(tag);
  if (className) el.className = className;
  if (text !== undefined) el.textContent = String(text);
  return el;
}
const current = () => data.threads.find(t => t.id === selected) ?? null;
// A settled message needs nothing more from anybody: an Architect reply, or a message that has its answer.
const settled = m => m.role === "architect" || m.state === "answered";
// The line above each message: who wrote it, its state and its task id. The style sheet hides a settled one from view
//   only. Test: `the line of a settled message is out of view and in reach`.
function metaText(m) {
  if (m.role === "architect") return "Architect · task " + m.task_id;
  if (m.state === "sent") return "You · sent · task " + m.task_id;
  if (m.state === "answered") return "You · answered · task " + m.task_id;
  if (m.state === "failed") return "You · " + (REFUSED.has(m.error) ? "not sent: " : "not confirmed: ") + m.error;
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
// Runs `change`, which may alter the height of the list, and keeps a follower at the end when it did.
function resized(change) {
  readScroll();
  const height = $("scroller").clientHeight;
  change();
  if ($("scroller").clientHeight !== height) follow();
}
// Why: the dot alone tells nobody the state. What: the card above the composer shows the label and detail in every state but `online`,
//   where the dot's button shows them. An unchanged state is not rebuilt, so a poll does not announce it again.
// Test: `every offline state shows its explanation without a click`, `the online detail opens from the dot`.
function renderStatus() {
  const name = STATES[state] ? state : "disconnected", s = STATES[name], offline = name !== "online";
  renderComposer();
  if (name === shownState) return;
  shownState = name;
  resized(() => {
    const box = $("status"), dot = $("connection");
    box.className = "status " + name;
    box.replaceChildren(node("strong", "", s.label), node("span", "", s.detail));
    dot.className = "connection " + name;
    dot.ariaLabel = "Connection: " + s.label;
    dot.ariaExpanded = String(offline);
    dot.ariaDisabled = String(offline); // Nothing to open: the detail is already shown.
    $("text").placeholder = s.send ? "Message the Architect" : "Cannot send: " + s.label;
  });
}
function say(text, error = true) {
  if ($("notice").textContent === text) return; // Written again, it would be announced again.
  resized(() => {
    $("notice").className = error ? "error" : "";
    $("notice").textContent = text;
  });
}
// Fits the composer to its text, up to MAX_ROWS lines. Measuring at one row can clamp the list, so its place is put back.
function fitText() {
  resized(() => {
    const text = $("text"), list = $("scroller"), {scrollTop} = list;
    text.rows = 1;
    while (text.rows < MAX_ROWS && text.scrollHeight > text.clientHeight) text.rows++;
    list.scrollTop = scrollTop;
  });
}
function setText(value) {
  $("text").value = value;
  fitText();
}
// #14813: the page's own name and site in a box of their own; what the panel says of it stands below, outside the box.
function pageLines({title, site, state}) {
  const said = node("p", "page-state", state);
  if (title === undefined) return [said];
  const box = node("div", "page-sent", "");
  box.append(node("span", "page-label", "Attached page"), node("bdi", "page-title", title), node("bdi", "page-site", site));
  return [box, said];
}
function messageItem(m) {
  const li = node("li", "message " + (m.role === "architect" ? "architect" : "owner") + (m.state === "failed" ? " failed" : "")
    + (settled(m) ? " settled" : ""));
  const meta = node("div", "meta", metaText(m));
  if (m.role === "owner" && m.state === "sent" && Number.isFinite(m.at)) {
    const el = node("span", "wait", waitText(m.at));
    el.ariaLive = "off"; // The list is a live region; an advancing figure is not news.
    meta.append(el);
    waits.push({el, at:m.at});
  }
  li.append(meta, node("div", "body", m.text));
  if (m.state === "failed") li.append(node("p", "note", failText(m.error)));
  const page = AttachedPage.line(m); // #14813
  if (page) li.append(...pageLines(page));
  return li;
}
// Why: a new reply must be on screen for a reader at the end, and must not move one who scrolled up (#13420).
// What: rebuilds the list only when the open thread or its messages changed. Opening a thread starts from its
//   latest message. `block:"nearest"` shows the end of a short message and the start of one taller than the list.
//   A reader who scrolled up keeps the text at the top of the view: its message, or one above it, can settle and lose
//   its line.
// Test: `a new reply scrolls into view when the list is at the bottom`, `opening a thread shows its latest message
//   and follows it`, `a message that settles does not move a reader`,
//   `the message being read settles in place`.
function renderMessages(thread) {
  const messages = thread?.messages ?? [], next = JSON.stringify([selected, messages, messages.map(AttachedPage.line)]);
  if (next === shown) return;
  shown = next;
  readScroll();
  waits = [];
  const list = $("messages"), bodyOf = li => li.children[1].getBoundingClientRect(), topOf = i => bodyOf(list.children[i]).top;
  const edge = $("scroller").getBoundingClientRect().top, reading = !following && shownThread === selected;
  const at = reading ? [...list.children].findIndex(li => bodyOf(li).bottom > edge) : -1;
  const from = at < 0 ? 0 : topOf(at), held = at < 0 ? -1 : messages.findIndex(m => m.key === shownKeys[at]);
  list.replaceChildren(...messages.map(messageItem));
  shownKeys = messages.map(m => m.key);
  if (held >= 0 && Math.abs(topOf(held) - from) >= 1) {
    $("scroller").scrollTop += topOf(held) - from;
    listTop = $("scroller").scrollTop;
  }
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
// Tells the worker the open thread's unread reply is on screen; a hidden panel or an open history has shown it to nobody.
function markRead() {
  const thread = current();
  if (!thread?.unread || document.hidden || historyOpen) return;
  // A lost message leaves the mark stored; the next render or reopen sends it again.
  chrome.runtime.sendMessage({type:"panel_read", thread:thread.id, reply_id:thread.unread}).catch(() => {});
}
const joined = (a, b) => ({text:[a.text, b.text].filter(Boolean).join("\n\n"), note:a.note || b.note});
// Text for a chat that is no longer stored goes to the next new chat, the key null.
const homeOf = id => data.threads.some(t => t.id === id) ? id : null;
const draftOf = id => drafts.get(id) ?? {text:"", note:""};
// Why: text written for one chat must not be sent to another, and must not be lost.
// What: puts the composer's text away under its chat and shows that of the selected one. Text typed before there was
//   any chat goes along to the first one shown, unless a send is making its chat.
// Test: `text put back after a lost answer stays with its chat`, `a switch while the first chat is made keeps each text
//   with its chat`.
function switchDraft() {
  if (composing === selected) return;
  const held = {text:$("text").value, note}, along = composing === null && !creating;
  if (!along) drafts.set(homeOf(composing), joined(held, draftOf(homeOf(composing))));
  const next = along ? joined(held, draftOf(selected)) : draftOf(selected);
  drafts.delete(selected);
  composing = selected;
  note = next.note;
  setText(next.text);
  say(note);
}
// The new chat `id` takes the text held for a chat not made yet.
function adopt(id) {
  if (creating || !drafts.has(null)) return;
  const held = draftOf(null);
  drafts.delete(null);
  addText(id, held);
}
// Puts `held` above the text of the chat `id`: in the composer when that chat is open, else in its draft.
function addText(id, held) {
  if (id !== composing) return void drafts.set(id, joined(held, draftOf(id)));
  const all = joined(held, {text:$("text").value, note});
  note = all.note;
  setText(all.text);
  say(note);
}
function open(id) {
  selected = id;
  showHistory(false);
  focusComposer();
  // If this is lost the panel only reopens on the earlier selection.
  chrome.runtime.sendMessage({type:"panel_select", thread:id}).catch(() => {});
}
// A composer that may not send is disabled and takes no focus.
function focusComposer() {
  $($("text").disabled ? "history-toggle" : "text").focus();
}
// Why: the history covers the chat, so nothing under it may take focus or count as read while it is open.
// Test: `the history opens, closes and returns focus by keyboard`, `a reply under the open history stays unread`.
function showHistory(show) {
  historyOpen = show;
  $("history").hidden = !show;
  $("scroller").inert = $("composer").inert = show;
  $("history-toggle").ariaExpanded = String(show);
  render();
}
function threadRow(t, unseen) {
  const button = node("button", t.id === selected ? "thread selected" : "thread", t.title);
  button.type = "button";
  button.value = t.id;
  if (t.id === selected) button.ariaCurrent = "true";
  if (unseen) button.append(node("span", "unread", " · new reply"));
  button.addEventListener("click", () => open(t.id));
  const li = node("li");
  li.append(button);
  return li;
}
// Rebuilds the history only when a row changed, and keeps the focus on the thread that held it.
function renderThreads() {
  const rows = data.threads.map(t => ({t, unseen:!!t.unread && (t.id !== selected || historyOpen)}));
  const next = JSON.stringify([selected, rows.map(({t, unseen}) => [t.id, t.title, unseen])]);
  if (next === shownThreads) return;
  shownThreads = next;
  const held = historyOpen ? document.activeElement?.closest(".thread")?.value : undefined;
  $("threads").replaceChildren(...rows.map(({t, unseen}) => threadRow(t, unseen)));
  if (held !== undefined) threadButtons().find(b => b.value === held)?.focus();
  const count = rows.filter(row => row.unseen).length;
  $("no-threads").hidden = rows.length > 0;
  $("unread-badge").hidden = count === 0;
  $("unread-badge").textContent = count > 9 ? "9+" : count;
  $("history-toggle").ariaLabel = count ? "Chat history, " + count + " with a new reply" : "Chat history";
}
const threadButtons = () => [...$("threads").children].map(li => li.children[0]);
function render() {
  if (!current() && !creating) selected = (data.threads.find(t => t.id === data.selected) ?? data.threads[0])?.id ?? null;
  renderThreads();
  const thread = current();
  $("empty").hidden = !!thread?.messages?.length;
  renderMessages(thread);
  switchDraft();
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
  void AttachedPage.poll(); // #14813
}
// Makes a chat and answers its id; the caller selects it.
async function newThread() {
  const reply = await chrome.runtime.sendMessage({type:"panel_thread"});
  if (reply?.ok !== true) throw new Error(reply?.error || "Could not create a thread");
  await load();
  return reply.thread;
}
$("new-thread").addEventListener("click", () => {
  if (historyOpen) showHistory(false);
  say(note);
  newThread().then(id => {
    adopt(id);
    selected = id;
    render();
    focusComposer();
  }).catch(error => say("Could not start a new chat: " + error.message));
});
$("history-toggle").addEventListener("click", () => {
  showHistory(!historyOpen);
  if (historyOpen) (threadButtons().find(b => b.value === selected) ?? $("history-toggle")).focus();
});
document.addEventListener("keydown", event => {
  if (event.key !== "Escape" || !historyOpen) return;
  event.preventDefault();
  showHistory(false);
  $("history-toggle").focus();
});
$("threads").addEventListener("keydown", event => {
  const rows = threadButtons(), at = rows.indexOf(document.activeElement);
  const to = {ArrowDown:at + 1, ArrowUp:at - 1, Home:0, End:rows.length - 1}[event.key];
  if (to === undefined) return;
  event.preventDefault();
  rows[to]?.focus();
});
$("connection").addEventListener("click", () => {
  const dot = $("connection");
  if (dot.ariaDisabled !== "true") resized(() => { dot.ariaExpanded = String(dot.ariaExpanded !== "true"); });
});
$("text").addEventListener("input", fitText);
// Shows how a send to `to` ended. The notice stays outside the history, and names the chat when another one is open.
function sayResult(to, text, error) {
  const chat = data.threads.find(t => t.id === to);
  const result = to === composing || !chat ? text : chat.title + ": " + text;
  say(note && note !== result ? note + " " + result : result, error || !!note);
}
// Puts the text of a send that nothing stored back with its chat, above any text typed since.
function putBack(to, text, why) {
  to = homeOf(to);
  addText(to, {text, note:why});
  if (to !== composing) sayResult(to, why + (to === null ? " The text is kept for your next new chat." : " The text is kept in that chat."), true);
}
// Why: a message the worker did not store must not lose the owner's text, and only a known refusal proves that it was
//   not delivered. What: sends `text` to the chat `to`, or to a new one when `to` is null, whichever chat is open by
//   then. A stored message shows its result in the list, which nobody sees or hears under the history or behind another
//   chat; then the notice says it.
// Test: `a refused send keeps the text and says it was not sent`, `a lost answer never says the message was not sent`,
//   `a first chat that cannot be made keeps the text and says so`, `the result of a send shows while the history is open`.
// #14813: `page` is the one the composer showed at the send. A tab that shows another one, or other frames, by
//   then sends nothing: the text comes back and the composer shows what is there. Test: `a page that changed before the send sends nothing`.
async function sendText(to, text, page) {
  if (to === null) {
    creating = true;
    try {
      to = await newThread();
    } catch (error) {
      creating = false;
      putBack(null, text, "Not sent. Could not start a new chat: " + error.message);
      return render();
    }
    creating = false;
    adopt(to);
    selected ??= to;
    render();
  }
  const reply = await chrome.runtime.sendMessage({type:"panel_send", thread:to, text, ...page}).catch(() => null);
  if (reply?.card) AttachedPage.show(reply.card);
  if (page) void AttachedPage.poll();
  if (reply?.ok !== true && !reply?.key) return putBack(to, text, failText(reply?.error));
  if (historyOpen || to !== composing) sayResult(to, reply.ok ? "Message sent." : failText(reply.error), !reply.ok);
}
$("composer").addEventListener("submit", event => {
  event.preventDefault();
  const text = $("text").value;
  if (!text.trim() || busy) return;
  busy = true;
  const page = AttachedPage.attached(), along = page ? {page, ...AttachedPage.beside()} : undefined;
  note = "";
  say("");
  setText("");
  $("text").focus(); // The send button is about to be disabled, which would drop the focus.
  renderComposer();
  void sendText(composing, text, along).finally(() => {
    busy = false;
    renderComposer();
  });
});
void load().finally(poll); // The first poll asks about the pages of the stored messages.
setInterval(() => { refreshWaits(); void poll(); }, POLL_MS);
