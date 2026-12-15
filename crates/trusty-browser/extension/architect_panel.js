// #13300: the Architect side panel page (P2).
// Why: the owner talks to the live Architect from a side panel; the worker carries every request over the
//   paired native port (panel_link.js), so this page holds no secret and drives no browser API.
// What: renders the threads and messages the worker stores under KEY, re-rendering on storage.onChanged; sends
//   `panel_thread`, `panel_send` and `panel_status` to the worker. Status is polled every POLL_MS only while this
//   page is open. All text goes through textContent; the page builds no markup from data.
// Test: tests/js/architect_panel.test.mjs.
const KEY = "architect_panel", POLL_MS = 15000;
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
function renderComposer() {
  const allowed = STATES[state]?.send === true;
  $("text").disabled = !allowed;
  $("send").disabled = busy || !allowed;
}
function renderStatus() {
  const s = STATES[state] ?? STATES.disconnected;
  const box = $("status");
  box.className = "status " + (STATES[state] ? state : "disconnected");
  box.replaceChildren(node("strong", "", s.label), node("span", "", s.detail));
  renderComposer();
}
function render() {
  if (!current()) selected = data.threads[0]?.id ?? null;
  $("threads").replaceChildren(...data.threads.map(t => {
    const button = node("button", t.id === selected ? "thread secondary selected" : "thread secondary", t.title);
    button.addEventListener("click", () => { selected = t.id; render(); });
    const li = node("li");
    li.append(button);
    return li;
  }));
  const thread = current();
  $("empty").hidden = !!thread;
  $("messages").replaceChildren(...(thread?.messages ?? []).map(m => {
    const li = node("li", "message " + (m.role === "architect" ? "architect" : "owner") + (m.state === "failed" ? " failed" : ""));
    li.append(node("div", "meta", metaText(m)), node("div", "body", m.text));
    return li;
  }));
  renderComposer();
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
setInterval(poll, POLL_MS);
