// Rendering timing observer for page_timing (#13486, docs/specs DOC-97 section 5).
// Why: an agent must learn how a leased page renders without a general script-execution tool (DOC-97 4.2), and
//   a hidden tab draws no frames, so its paint entries would not describe what a user sees (DOC-97 5.7).
// What: `observe` checks the lease's document, turns CDP focus emulation on for a hidden tab when
//   `focus_emulation` is true (over TrustyEmulation.claim's attachment), injects the fixed `pageTiming` into that
//   document only, and turns emulation off again on every exit path: return, refusal, `cancel` (grant end, a
//   dropped native link) and the SLACK bound. `pageTiming` reads the page's own performance entries through
//   buffered PerformanceObservers and disconnects them before it returns; no observer, timer or global outlives
//   the call. `summarize` redacts again: origin and path only, element tag names only, times rounded to 0.1 ms.
//   It never navigates, reloads, dispatches input or writes to the page. Top-level code touches no `chrome` API.
// Test: tests/js/timing.test.mjs.
globalThis.TrustyTiming = (() => {
  const KINDS = ["navigation", "paint", "lcp", "interaction", "layout_shift"];
  // The result key of each kind (DOC-97 5.3).
  const KEYS = {navigation:"navigation", paint:"paint", lcp:"lcp", interaction:"interactions", layout_shift:"layout_shift"};
  const MAX_WINDOW = 30000, MAX_ENTRIES = 200;
  // Bound on a whole observation past window_ms: claim's 4 s worst case plus the injection. The broker waits
  //   PAGE_WAIT (8 s) past window_ms, so this refusal always reaches it.
  const SLACK = 6000;
  // Prefix of an observation's isolated-world stop slot; each run adds a random suffix, so two runs on one tab
  //   and an early cancel never reach each other's slot (#13486). The slot is deleted when the run returns.
  const STOP = "__trustyTimingStop_";
  const NAV_TYPES = ["navigate", "reload", "back_forward", "prerender"];
  const TAG = /^[a-z][a-z0-9-]{0,63}$/;
  // A path segment masked as `:id`: digits, a UUID, or an opaque token of 20 or more [A-Za-z0-9_-] with a digit or
  //   an uppercase letter (#13486). A lowercase word slug (`portfolio-summary-dashboard`) is kept.
  const ID = /^(?:[0-9]+|[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}|(?=[A-Za-z0-9_-]*[0-9A-Z])[A-Za-z0-9_-]{20,})$/;
  // The broker sends the settings the worker validates; trace_id stays in the broker.
  const spec = {
    kinds:v => Array.isArray(v) && v.length >= 1 && v.length <= KINDS.length && new Set(v).size === v.length &&
      v.every(k => KINDS.includes(k)),
    window_ms:v => Number.isInteger(v) && v >= 0 && v <= MAX_WINDOW,
    max_entries:v => Number.isInteger(v) && v >= 1 && v <= MAX_ENTRIES,
    focus_emulation:v => typeof v === "boolean",
  };
  const refuse = (error, fields = {}) => Object.assign(new Error(error), {fields});
  // stop key -> {tab, grant, document, key, cancelled} of each running observation.
  const running = new Map();
  const stopKey = () => STOP + [...crypto.getRandomValues(new Uint8Array(16))].map(b => b.toString(16).padStart(2, "0")).join("");

  // Injected into the lease's document and serialized by Chrome, so it is self-contained. Reads only the page's
  //   own performance entries; returns numbers, enum names and tag names. Every observer is disconnected and the
  //   stop slot deleted before it returns.
  async function pageTiming({kinds, windowMs, maxEntries, stopKey}) {
    if (!/^https?:$/.test(location.protocol) || typeof PerformanceObserver !== "function" ||
        typeof performance?.getEntriesByType !== "function") return {error:"ObserveUnsupported"};
    const want = new Set(kinds);
    const supported = PerformanceObserver.supportedEntryTypes || [];
    const TYPES = {lcp:"largest-contentful-paint", interaction:"event", layout_shift:"layout-shift"};
    const seen = {lcp:[], interaction:[], layout_shift:[]};
    const observers = [];
    let stopped = null;
    try {
      for (const [kind, type] of Object.entries(TYPES)) {
        if (!want.has(kind) || !supported.includes(type)) continue;
        const observer = new PerformanceObserver(list => { seen[kind].push(...list.getEntries()); });
        observers.push([kind, observer]);
        observer.observe(type === "event" ? {type, buffered:true, durationThreshold:16} : {type, buffered:true});
      }
      await new Promise(done => {
        const timer = setTimeout(done, windowMs);
        globalThis[stopKey] = () => { clearTimeout(timer); stopped = "cancelled"; done(); };
      });
    } finally {
      for (const [kind, observer] of observers) {
        try { seen[kind].push(...observer.takeRecords()); } catch { /* nothing more to read */ }
        observer.disconnect();
      }
      delete globalThis[stopKey];
    }
    const round = v => Math.round(Math.max(0, Number(v) || 0) * 10) / 10;
    const share = v => Math.round(Math.max(0, Number(v) || 0) * 10000) / 10000;
    const count = v => Math.max(0, Math.trunc(Number(v) || 0));
    const tag = node => {
      const name = node?.tagName;
      return typeof name === "string" && /^[A-Za-z][A-Za-z0-9-]{0,63}$/.test(name) ? name.toLowerCase() : null;
    };
    const ID = /^(?:[0-9]+|[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}|(?=[A-Za-z0-9_-]*[0-9A-Z])[A-Za-z0-9_-]{20,})$/;
    const paints = performance.getEntriesByType("paint");
    const visibility = supported.includes("visibility-state") ? performance.getEntriesByType("visibility-state") : [];
    const out = {ok:true, stopped,
      page:location.origin + location.pathname.split("/").map(s => ID.test(s) ? ":id" : s).join("/"),
      // The tab started hidden: its load was not drawn (DOC-97 5.7, background_load).
      loaded_hidden:visibility.length ? visibility[0].name === "hidden" :
        paints.length === 0 && document.visibilityState === "hidden",
      truncated:{interactions:0, layout_shift:0}};
    if (want.has("navigation")) {
      const nav = performance.getEntriesByType("navigation")[0];
      out.navigation = nav ? {type:["navigate", "reload", "back_forward", "prerender"].includes(nav.type) ?
        nav.type : "navigate", ttfb_ms:round(nav.responseStart), dom_content_loaded_ms:round(nav.domContentLoadedEventEnd),
        load_ms:round(nav.loadEventEnd), transfer_size:count(nav.transferSize)} : null;
    }
    if (want.has("paint")) {
      const at = name => { const e = paints.find(p => p.name === name); return e ? round(e.startTime) : null; };
      out.paint = paints.length ? {first_paint_ms:at("first-paint"), first_contentful_paint_ms:at("first-contentful-paint")} : null;
    }
    if (want.has("lcp")) {
      const last = seen.lcp[seen.lcp.length - 1];
      out.lcp = last ? {time_ms:round(last.renderTime || last.loadTime || last.startTime), size:count(last.size),
        element:tag(last.element)} : null;
    }
    if (want.has("interaction")) {
      const events = seen.interaction.filter(e => e.interactionId > 0);
      out.interactions = supported.includes("event") ? events.slice(0, maxEntries).map(e => ({
        kind:/^[a-z]{1,32}$/.test(e.name) ? e.name : "other", start_ms:round(e.startTime), duration_ms:round(e.duration),
        input_delay_ms:round(e.processingStart - e.startTime), processing_ms:round(e.processingEnd - e.processingStart),
        presentation_delay_ms:round(e.startTime + e.duration - e.processingEnd), target:tag(e.target)})) : null;
      out.truncated.interactions = Math.max(0, events.length - maxEntries);
    }
    if (want.has("layout_shift")) {
      const shifts = seen.layout_shift.filter(e => !e.hadRecentInput);
      out.layout_shift = supported.includes("layout-shift") ? {score:share(shifts.reduce((s, e) => s + (Number(e.value) || 0), 0)),
        count:shifts.length, entries:shifts.slice(0, maxEntries).map(e => ({start_ms:round(e.startTime), value:share(e.value)}))} : null;
      out.truncated.layout_shift = Math.max(0, shifts.length - maxEntries);
    }
    return out;
  }
  // Injected by `cancel`: ends the running observation early; it then returns what it saw.
  function pageTimingStop(key) { globalThis[key]?.(); }

  const num = v => Number.isFinite(v) && v >= 0 ? Math.round(v * 10) / 10 : 0;
  const whole = v => Number.isInteger(v) && v >= 0 ? v : 0;
  const tagOf = v => typeof v === "string" && TAG.test(v) ? v : null;
  const object = v => v !== null && typeof v === "object" && !Array.isArray(v);
  // Origin plus path, each digit, UUID or opaque-token segment as `:id`; null for anything but http(s) (DOC-97 4.8).
  function redactPage(url) {
    let u;
    try { u = new URL(String(url)); } catch { return null; }
    if (u.protocol !== "https:" && u.protocol !== "http:") return null;
    return u.origin + u.pathname.split("/").map(s => ID.test(s) ? ":id" : s).join("/");
  }
  // One cleaner per kind: only the contract's keys, each coerced to its type, so nothing else leaves the worker.
  const CLEAN = {
    navigation:v => object(v) ? {type:NAV_TYPES.includes(v.type) ? v.type : "navigate", ttfb_ms:num(v.ttfb_ms),
      dom_content_loaded_ms:num(v.dom_content_loaded_ms), load_ms:num(v.load_ms), transfer_size:whole(v.transfer_size)} : null,
    paint:v => object(v) ? {first_paint_ms:v.first_paint_ms === null ? null : num(v.first_paint_ms),
      first_contentful_paint_ms:v.first_contentful_paint_ms === null ? null : num(v.first_contentful_paint_ms)} : null,
    lcp:v => object(v) ? {time_ms:num(v.time_ms), size:whole(v.size), element:tagOf(v.element)} : null,
    interaction:(v, max) => Array.isArray(v) ? v.slice(0, max).filter(object).map(e => ({
      kind:typeof e.kind === "string" && /^[a-z]{1,32}$/.test(e.kind) ? e.kind : "other", start_ms:num(e.start_ms),
      duration_ms:num(e.duration_ms), input_delay_ms:num(e.input_delay_ms), processing_ms:num(e.processing_ms),
      presentation_delay_ms:num(e.presentation_delay_ms), target:tagOf(e.target)})) : null,
    layout_shift:(v, max) => object(v) ? {score:Number.isFinite(v.score) && v.score >= 0 ? v.score : 0, count:whole(v.count),
      entries:Array.isArray(v.entries) ? v.entries.slice(0, max).filter(object).map(e => ({start_ms:num(e.start_ms),
        value:Number.isFinite(e.value) && e.value >= 0 ? e.value : 0})) : []} : null,
  };
  // Why: the reply leaves the extension; a page could have reached `raw` through any path we missed.
  // What: builds DOC-97 5.3's result from `raw` (pageTiming's answer): the requested kinds only, `drawn` from
  //   `reason` (null, "hidden_tab" or "debugger_busy") unless the tab loaded hidden ("background_load", lcp null).
  // Test: tests/js/timing.test.mjs `the result carries no query, cookie, header, token or page text`.
  function summarize(raw, req, reason) {
    const drawnReason = raw?.loaded_hidden === true ? "background_load" : reason;
    const out = {document:req.document, page:redactPage(raw?.page), drawn:drawnReason === null, drawn_reason:drawnReason,
      stopped:raw?.stopped === "cancelled" ? "cancelled" : null};
    for (const kind of KINDS) {
      if (req.kinds.includes(kind)) out[KEYS[kind]] = CLEAN[kind](raw?.[KEYS[kind]], req.max_entries);
    }
    if (drawnReason === "background_load" && "lcp" in out) out.lcp = null;
    out.truncated = {interactions:whole(raw?.truncated?.interactions), layout_shift:whole(raw?.truncated?.layout_shift)};
    return out;
  }

  // Runs pageTiming in the lease's document, bounded at `deadline`; a refused injection on a moved document is
  //   DocumentChanged, on the lease's document ObserveUnsupported.
  async function inject(req, deps, windowMs, deadline, key) {
    let timer, hit;
    const late = new Promise((_, reject) => {
      timer = setTimeout(() => reject(refuse("BrowserDisconnected", {tab:req.tab, reason:"observer_timeout",
        site:"timing.bound"})), Math.max(0, deadline - Date.now()));
    });
    try {
      [hit] = await Promise.race([chrome.scripting.executeScript({target:{tabId:req.tab, documentIds:[req.document]},
        func:pageTiming, args:[{kinds:req.kinds, windowMs, maxEntries:req.max_entries, stopKey:key}]}), late]);
    } catch (error) {
      if (error?.fields) throw error;
      const now = await deps.probe(req.tab);
      if (now.access && now.document === req.document) throw refuse("ObserveUnsupported", {tab:req.tab});
      throw refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    } finally { clearTimeout(timer); }
    if (hit?.result?.ok !== true || hit.documentId !== req.document) throw refuse("ObserveUnsupported", {tab:req.tab});
    return hit.result;
  }

  // Why: page_timing must read a hidden tab as drawn, yet leave the tab exactly as it found it (DOC-97 5.4, 5.7).
  // What: probes first and refuses DocumentChanged off the lease's document. A hidden tab with focus_emulation
  //   takes the tab's debugger turn and sends Emulation.setFocusEmulationEnabled {enabled:true}; a refused turn
  //   or enable observes as-is with drawn_reason "debugger_busy". The finally block sends {enabled:false} and
  //   ends the turn on every exit path. These two commands are its only state-changing calls.
  // Test: tests/js/timing.test.mjs `a hidden tab is observed drawn and its focus emulation restored`,
  //   `focus emulation is restored when the observer fails, is cancelled or times out`.
  async function observe(req, deps) {
    const changed = now => refuse("DocumentChanged", {tab:req.tab, access:now.access, document:now.document});
    if (req.document === null) throw changed(await deps.probe(req.tab));
    const first = await deps.probe(req.tab);
    if (!first.access || first.document !== req.document) throw changed(first);
    const deadline = Date.now() + req.window_ms + SLACK;
    const run = {tab:req.tab, grant:req.grant, document:req.document, key:stopKey(),
      cancelled:deps.stopped?.() === true}; // #12983: the user's Cancel can come before this.
    running.set(run.key, run);
    const cdp = (method, params) => chrome.debugger.sendCommand({tabId:req.tab}, method, params);
    let turn = null, focusing = false, reason = null;
    try {
      if (await deps.hidden(req.tab)) {
        if (!req.focus_emulation) reason = "hidden_tab";
        else {
          try { turn = await deps.claim(req.tab); } catch { reason = "debugger_busy"; }
          if (turn) {
            focusing = true;
            try { await cdp("Emulation.setFocusEmulationEnabled", {enabled:true}); } catch { reason = "debugger_busy"; }
          }
        }
      }
      const raw = await inject(req, deps, run.cancelled ? 0 : req.window_ms, deadline, run.key);
      return summarize(run.cancelled ? {...raw, stopped:"cancelled"} : raw, req, reason);
    } finally {
      running.delete(run.key);
      if (focusing) await cdp("Emulation.setFocusEmulationEnabled", {enabled:false}).catch(() => {});
      if (turn) await turn.release(turn.own);
    }
  }

  // Ends one observation early through its own stop slot; it returns its partial result with stopped "cancelled".
  async function stop(run) {
    if (run.cancelled) return;
    run.cancelled = true;
    await chrome.scripting.executeScript({target:{tabId:run.tab, documentIds:[run.document]}, func:pageTimingStop,
      args:[run.key]}).catch(() => {});
  }
  const stopWhere = keep => Promise.all([...running.values()].filter(keep).map(stop));
  // Ends every observation running on `tabId`.
  const cancel = tabId => stopWhere(run => run.tab === tabId);
  return {
    spec, KINDS, observe, cancel, summarize, pageTiming, pageTimingStop,
    // #13486: an observation ends with its grant, and with the native link (worker.js reconnect).
    async cancelGrant(grant) { await stopWhere(run => run.grant === grant); },
    async cancelAll() { await stopWhere(() => true); },
  };
})();
