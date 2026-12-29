// The checked reload of page_capture_network (#14546) and page_console_read (#11213); DOC-97 4.3, 4.8.1 and 4.8.2.
// Why: a reload can send a submitted form again, and only one place may hold the debugger commands that check it: the
//   console read is allowed them here and nowhere else (control 17 as amended on 2026-12-28).
// What: `create` makes the gate of one run on one tab. The tool calls `arm`, then `reload`, then `judged`, passes every
//   debugger event to `gated` while `on`, and calls `ungate` (while `armed`) and `end` in its teardown. Nothing is sent
//   before `arm`. The commands named in this file are all it sends, on the tab's own session or the event's.
//   `run` is netcapture.js `opened`; `state.detached` says that Chrome ended the attachment; `headers(tabId)`
//   says whether header rules keep their own bypass; `word` is what the tool does, for the `next` step of a refusal.
//   Top-level code touches no `chrome` API.
// Test: named at `create`; the console read in tests/js/console_reload.test.mjs.
globalThis.TrustyReloadGate = (() => {
  // #14546: how long Chrome may take to arm the check of a reload, and then to show the reload's request.
  const GATE_WAIT = 5000;
  // The `next` of each ReloadRefused `cause`. Each refusal keeps the page, except that `unconfirmed` cannot tell.
  //   `word` is what the tool does, capture or read.
  const next = word => ({
    form_result:"This page is the result of a submitted form, and a reload would send the form again. Nothing was sent. " +
      `${word[0].toUpperCase()}${word.slice(1)} with reload=false, or open the page's address with page_navigate and ${word} that page`,
    unsaved_input:"The page asks before it is left, often because of unsaved input. Its dialog was closed and the page " +
      `kept. Ask the user first, or ${word} with reload=false`,
    unconfirmed:"Chrome did not show whether the reload would send a form again, so it was stopped, and so was any form " +
      `the page sent at that moment. Read the page with page_read, then ${word} with reload=false or open its address ` +
      "with page_navigate"});
  const STEP = 100;
  const refuse = (error, fields = {}) => Object.assign(new Error(error), {fields});
  const within = (promise, ms) => Promise.race([promise, new Promise(done => setTimeout(done, ms))]);
  // The gates that may hold requests, of every run of either tool.
  const gates = new Set();
  // Why: the debugger's Page.reload sends a form again without asking (#14546; DOC-97 4.3), and only the reload's
  //   own request shows whether it would.
  // What: `arm` makes Chrome hold document requests, and bypasses the service worker, which would otherwise send
  //   the request out of sight. `gated` finds the reload's own request by its loader id, which Chrome names when
  //   the reload starts (Page.frameStartedNavigating), and judges only that one: a GET goes on and ends the hold;
  //   anything else, or a run stopped by then, is aborted, which keeps the page. While the hold is on, no
  //   other request of the top frame but a GET goes on either, and none of them proves the reload safe. A
  //   beforeunload dialog is dismissed. `judged` waits for the verdict and throws ReloadRefused without a GET.
  //   `halt` stops the load; it runs before anything that lets a held request go without a GET verdict: `ungate`,
  //   the end of the wait, a stop of the run, and our own detach of the tab (watchDetach). `undo` also answers a
  //   command of `arm` that Chrome finishes after the hold ended, unless a newer run of the tab, of either tool, holds
  //   requests by then.
  //   Not covered: Chrome's own detach (the user cancels the debugging bar), which leaves nothing to stop with.
  // Test: tests/js/netcapture.test.mjs `a reload of a form result is refused and sends nothing`,
  //   `a reload whose request cannot be checked is refused as unconfirmed`,
  //   `a capture stopped while its reload is on the way sends no request`,
  //   `our own detach during a reload stops the load first`,
  //   `another request of the page is no proof that a reload is safe`,
  //   `header rules that end during a reload leave the bypass on until it is judged`,
  //   `a hold Chrome confirms too late is taken back`; real Chromium in tests/extension/test_capture_reload.mjs.
  function create({tabId, run, state, headers, word}) {
    // An argument Chrome refuses throws before any Promise exists (#13580 fix3).
    const cdp = (method, params = {}, sessionId) => {
      try {
        return chrome.debugger.sendCommand(sessionId ? {tabId, sessionId} : {tabId}, method, params);
      } catch (error) { return Promise.reject(error); }
    };
    const gate = {tab:tabId, on:false, armed:false, sent:false, frame:null, loads:new Set(), verdict:null, answer:null, error:null,
      halted:null};
    run.halt = () => gate.sent && gate.verdict !== "get"
      ? gate.halted ??= cdp("Page.stopLoading").catch(() => {}) : null;
    // Each wait of the teardown; all of them end together STOP_WAIT after a stop.
    const bounded = (promise, ms) => Promise.race([within(promise, ms), run.late]);
    const unsafe = cause => refuse("ReloadRefused", {tab:tabId, cause, next:next(word)[cause]});
    const unhold = () => cdp("Fetch.disable").catch(() => {});
    // Active header rules (#14102) keep their own bypass.
    const unbypass = () => headers(tabId) ? null : cdp("Network.setBypassServiceWorker", {bypass:false}).catch(() => {});
    function undo() {
      if ([...gates].some(g => g !== gate && g.tab === tabId && g.armed)) return;
      void unhold();
      void unbypass();
    }
    async function arm() {
      gate.on = gate.armed = true;
      gates.add(gate);
      const step = async (method, params) => {
        if (!gate.armed || run.stopped || run.lost) throw new Error("the run is over");
        try { return await cdp(method, params); } finally { if (!gate.armed) undo(); }
      };
      const held = (async () => {
        gate.frame = (await step("Page.getFrameTree"))?.frameTree?.frame?.id;
        await step("Network.setBypassServiceWorker", {bypass:true});
        await step("Fetch.enable", {patterns:[{urlPattern:"*", resourceType:"Document", requestStage:"Request"}]});
        return typeof gate.frame === "string";
      })().catch(() => false);
      const sure = await Promise.race([within(held, GATE_WAIT), run.over]);
      if (!run.stopped && !run.lost && (sure !== true || gate.verdict)) throw unsafe("unconfirmed");
    }
    function gated(sid, method, p) {
      if (method === "Page.frameStartedNavigating") {
        if (gate.sent && p.frameId === gate.frame && /^reload/.test(p.navigationType)) gate.loads.add(p.loaderId);
      } else if (method === "Page.javascriptDialogOpening" && p.type === "beforeunload" && gate.sent && !gate.verdict) {
        gate.verdict = "unsaved_input";
        gate.answer = cdp("Page.handleJavaScriptDialog", {accept:false}, sid).catch(() => {});
      } else if (method === "Fetch.requestPaused") {
        const {requestId} = p, get = p.request?.method === "GET", own = gate.loads.has(p.networkId);
        const pass = own ? get && !run.stopped && !gate.verdict : get || p.frameId !== gate.frame;
        if (own) gate.verdict ??= pass ? "get" : "form_result";
        else if (!pass) gate.verdict ??= "unconfirmed";
        gate.answer = (pass ? cdp("Fetch.continueRequest", {requestId}, sid)
          : cdp("Fetch.failRequest", {requestId, errorReason:"Aborted"}, sid)).catch(() => {});
        // At once, so a form the reloaded page sends by itself is not held.
        if (gate.verdict === "get") { gate.on = false; gate.answer = unhold(); }
      }
    }
    async function ungate() {
      await bounded(run.halt(), 1000);
      if (gate.on) await bounded(unhold(), 1000);
      gate.on = gate.armed = false;
      await bounded(unbypass(), 1000);
    }
    async function judged() {
      const end = Date.now() + GATE_WAIT;
      let late = false; // A stopped run listens on until then: the page may still ask before it is left.
      void run.late.then(() => { late = true; });
      while (!gate.verdict && !gate.error && !state.detached && !run.lost && !late && Date.now() < end) {
        await within(run.late, STEP);
      }
      if (state.detached || run.lost || late) return;
      if (gate.error && !gate.verdict) throw gate.error;
      if (!gate.verdict) {
        gate.verdict = "unconfirmed";
        gate.answer = run.halt();
      }
      await bounded(gate.answer, 1000);
      if (run.stopped || run.lost) return;
      if (gate.verdict !== "get") throw unsafe(gate.verdict);
      await ungate();
    }
    const reload = () => {
      gate.sent = true;
      void cdp("Page.reload", {ignoreCache:false}).catch(e => { gate.error = e; });
    };
    const end = () => { gate.on = gate.armed = false; gates.delete(gate); };
    return Object.assign(gate, {arm, reload, gated, judged, ungate, end});
  }
  return {create, within};
})();
