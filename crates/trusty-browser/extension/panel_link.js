// #13300: the Architect side panel, worker side (P2). The broker contract is crates/trusty-browser/src/panel.rs.
// Why: the panel talks to the live Architect over the already paired, HMAC-authenticated native port, so the
//   worker, which owns that port, carries the panel's requests and the broker's replies; no new secret.
// What: request() sends `{id, op, ...}` with a fresh `p-<n>` id and resolves with the response of that id;
//   push() takes a `panel_reply` push (op, no id), stores it under KEY in the extension's local storage, then acks it.
//   The worker is the one writer of KEY; the panel page reads it and re-renders on storage.onChanged, and asks the
//   worker to save its selection (`selected`) and to clear a thread's `unread` (#13420). Message text is never logged.
// Test: tests/js/architect_panel.test.mjs.
globalThis.TrustyPanelLink = ({origin, storageReady, send, architect, deniedFrames}) => {
  const KEY = "architect_panel", THREAD = /^[A-Za-z0-9._-]{1,64}$/, ERROR = /^[A-Za-z]{1,40}$/;
  const MAX_TEXT = 4000, REQUEST_MS = 10000, KEEP_MESSAGES = 500, KEEP_SEEN = 1000;
  const PANEL_TYPES = ["panel_status", "panel_send", "panel_thread", "panel_select", "panel_read",
    "panel_page", "panel_pages"]; // #14813
  const pending = new Map();
  let serial = 0;
  const random = n => Array.from(crypto.getRandomValues(new Uint8Array(n)), b => b.toString(16).padStart(2, "0")).join("");
  // The broker's rule (panel_send.rs `is_control`): C0 controls except tab, newline and CR, plus DEL.
  const control = text => [...text].some(c => {
    const n = c.codePointAt(0);
    return (n < 32 && n !== 9 && n !== 10 && n !== 13) || n === 127;
  });

  // A request frame on the active port; resolves with the broker's `{id, ok, ...}`, never rejects.
  function request(frame) {
    const id = "p-" + ++serial;
    return new Promise(resolve => {
      const timer = setTimeout(() => { if (pending.delete(id)) resolve({ok:false, error:"Timeout"}); }, REQUEST_MS);
      pending.set(id, reply => { clearTimeout(timer); resolve(reply); });
      if (!send({id, ...frame})) {
        pending.delete(id);
        clearTimeout(timer);
        resolve({ok:false, error:"NotConnected"});
      }
    });
  }
  // A frame with an id and no op answers one of our requests; an unmatched one (late, after Timeout) is dropped.
  function response(msg) {
    const done = pending.get(msg.id);
    if (!done) return false;
    pending.delete(msg.id);
    done(msg);
    return true;
  }
  // The port closed: every open request fails as NotConnected.
  function closed() {
    for (const [id, done] of [...pending]) { pending.delete(id); done({ok:false, error:"NotConnected"}); }
  }

  const attached = TrustyPanelPage({request, deniedFrames}); // #14813
  const wellFormed = data => !!data && Array.isArray(data.threads) && Array.isArray(data.seen);
  let chain = Promise.resolve();
  // Serialized read-modify-write of KEY; resolves with edit's result once the write landed, rejects if it failed.
  function change(edit) {
    const step = chain.then(async () => {
      await storageReady;
      const {[KEY]:stored} = await chrome.storage.local.get(KEY);
      const data = wellFormed(stored) ? stored : {threads:[], seen:[]};
      const out = edit(data);
      await chrome.storage.local.set({[KEY]:data});
      return out;
    });
    chain = step.catch(() => {});
    return step;
  }
  const trim = (list, keep) => list.splice(0, Math.max(0, list.length - keep));
  function newThread(data, id = "t-" + random(6), title = "Thread " + (data.threads.length + 1)) {
    const thread = {id, title, created:Date.now(), messages:[]};
    data.threads.push(thread);
    return thread;
  }

  // Why: delivery is at-least-once and repeats on every reconnect until acked, so nothing may be lost or shown twice.
  // What: a well-formed reply is stored under its thread (made if unknown) unless its reply_id was seen; the owner
  //   messages it answers turn `answered`, and the thread's `unread` names it until the panel has shown it. The ack
  //   goes out only after the write landed, for a repeat too; a failed write sends no ack, so the broker pushes it
  //   again.
  // Test: `a reply lands under its own thread and marks the message answered`, `a repeated reply_id is stored once
  //   and acked again`, `a reply is acked only after it is stored`, `a reply with no panel open is stored and acked`.
  async function reply(msg) {
    const fields = ["thread", "task_id", "reply_id", "text"];
    if (fields.some(k => typeof msg[k] !== "string") || !THREAD.test(msg.thread) || !msg.reply_id) return;
    await change(data => {
      if (data.seen.includes(msg.reply_id)) return;
      const thread = data.threads.find(t => t.id === msg.thread) ?? newThread(data, msg.thread, msg.thread);
      for (const m of thread.messages) {
        if (m.role === "owner" && m.state === "sent" && m.task_id === msg.task_id) m.state = "answered";
      }
      thread.messages.push({key:"r-" + data.seen.length + "-" + random(4), role:"architect", text:msg.text,
        task_id:msg.task_id, reply_id:msg.reply_id, at:Date.now()});
      trim(thread.messages, KEEP_MESSAGES);
      thread.unread = msg.reply_id;
      data.seen.push(msg.reply_id);
      trim(data.seen, KEEP_SEEN);
    });
    await request({op:"panel_reply_ack", reply_id:msg.reply_id});
  }
  // A push (op, no id); true when it is the panel's.
  function push(msg) {
    if (msg.op !== "panel_reply") return false;
    void reply(msg).catch(() => {});
    return true;
  }

  // Why: the panel shows one of five offline states, each from a real signal (#13300 AC "offline states").
  // What: no answer (port down, handshake not active, Timeout, a refusal) is `disconnected`; then
  //   `configured:false`, `architect_live` false, "unknown" and true.
  // Test: `panel_status maps to the five offline states`.
  function stateOf(status) {
    if (status?.ok !== true) return "disconnected";
    if (status.configured !== true) return "unconfigured";
    if (status.architect_live === true) return "online";
    if (status.architect_live === false) return "architect_down";
    return "architect_unknown";
  }

  // Why: a failed send must show its error, a sent one its task id.
  // What: checks thread and text as the broker does, stores the message as `sending`, sends `owner_panel_send`,
  //   then stores `sent` with the task id or `failed` with the error code.
  //   #14813: `page` is the page the composer shows, `denied` its number of closed frames. Both are checked
  //   against the window's active tab first; when one changed, nothing is stored or sent and the answer carries the new
  //   card. A message without a page is sent as before.
  //   #14815: `told` is what the panel showed beside the page; an older broker gets the message without it.
  // Test: `a send stores sending, then sent with its task id`, `each send error code is stored on the message`,
  //   `the words shown beside the page go with it, and an older broker still gets the message`.
  async function sendText({thread, text, page:shown = null, window = null, denied, told}) {
    if (typeof thread !== "string" || !THREAD.test(thread) || typeof text !== "string" || !text.trim()
      || [...text].length > MAX_TEXT || control(text)) return {ok:false, error:"InvalidRequest"};
    let page = null;
    try { page = shown === null ? null : await attached.check(window, shown, denied); } catch (error) {
      return {ok:false, error:error.message, ...(error.card ? {card:error.card} : {})};
    }
    const key = "m-" + random(8);
    const known = await change(data => {
      const t = data.threads.find(x => x.id === thread);
      if (!t) return false;
      t.messages.push({key, role:"owner", text, state:"sending", at:Date.now()});
      trim(t.messages, KEEP_MESSAGES);
      return true;
    });
    if (!known) return {ok:false, error:"UnknownThread"};
    const frame = {op:"owner_panel_send", thread, text, ...(page ? {page} : {})};
    const named = page && typeof told === "string" && told !== "";
    let result = await request(named ? {...frame, told} : frame);
    // A broker from before #14815 refuses the field before it writes anything, and hands no page over.
    if (named && result?.ok !== true && result?.error === "InvalidRequest") result = await request(frame);
    const sent = result?.ok === true && typeof result.task_id === "string";
    const error = sent ? null : ERROR.test(result?.error ?? "") ? result.error : "SendFailed";
    // #14813: only the row id is stored with the message; the page itself is in memory (panel_page.js).
    const row = sent && page && typeof result.row_id === "string" ? result.row_id : null;
    if (row) await attached.sent(row, page);
    await change(data => {
      const m = data.threads.find(x => x.id === thread)?.messages.find(x => x.key === key);
      if (!m) return;
      if (sent) Object.assign(m, {state:"sent", task_id:result.task_id, ...(row ? {page:row} : {})});
      else Object.assign(m, {state:"failed", error});
    });
    return sent ? {ok:true, key, task_id:result.task_id} : {ok:false, key, error};
  }

  // Why: a page write of KEY could overwrite a reply being stored, so view state goes through change() too (#13420).
  // What: `panel_select` saves the open thread; `panel_read` clears `unread` only while it still names the reply the
  //   page showed, so a later reply keeps its mark. State stored before #13420 has neither field: nothing is unread.
  // Test: `the selected thread survives a panel reload`, `opening an unread thread clears its mark`,
  //   `saving the selection and read marks never overwrites a reply stored at the same time`.
  async function view(msg) {
    const known = await change(data => {
      const thread = data.threads.find(t => t.id === msg.thread);
      if (!thread) return false;
      if (msg.type === "panel_select") data.selected = thread.id;
      else if (thread.unread === msg.reply_id) delete thread.unread;
      return true;
    });
    return known ? {ok:true} : {ok:false, error:"UnknownThread"};
  }

  async function answer(msg) {
    if (msg.type === "architect_group") {
      if (!Number.isInteger(msg.tab)) return {ok:false, error:"InvalidRequest"};
      await architect(msg.tab);
      return {ok:true};
    }
    if (msg.type === "panel_thread") return {ok:true, thread:await change(data => data.selected = newThread(data).id)};
    if (msg.type === "panel_select" || msg.type === "panel_read") return view(msg);
    if (msg.type === "panel_send") return sendText(msg);
    // #14813: the page of the panel's window, and what became of the pages sent before.
    if (msg.type === "panel_page") return {ok:true, card:await attached.shown(msg.window)};
    if (msg.type === "panel_pages") return {ok:true, ...await attached.states()};
    return {ok:true, state:stateOf(await request({op:"panel_status"}))};
  }
  // The panel page may ask for status, threads and sends; the popup only for the Architect group.
  function claims(msg, sender) {
    if (sender?.id !== chrome.runtime.id) return false;
    if (sender.url === origin + "/architect_panel.html") return PANEL_TYPES.includes(msg?.type);
    return sender.url === origin + "/setup.html" && msg?.type === "architect_group";
  }
  function message(msg, reply) {
    answer(msg).then(reply, error => reply({ok:false, error:ERROR.test(error?.message ?? "") ? error.message : "Failed"}));
    return true;
  }
  return {request, response, closed, push, stateOf, claims, message};
};
