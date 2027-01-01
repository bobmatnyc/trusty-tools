// The console read of page_console_read (#11213; DOC-97 4.8.2).
// Why: an agent on a leased tab needs the page's console messages, script errors and failed requests, and the
//   console also holds what the page never shows and what a hostile page writes there.
// What: `read` checks the lease's document, takes the tab's debugger turn (TrustyEmulation.claim), turns Network,
//   auto-attach and Runtime on, for which Chrome replays what it stored, and listens for `window_ms`. An event
//   leaves one raw entry (no object content, no header, no body) in a buffer of MAX_BUFFER, where the newest push out
//   the oldest. After the tab is free again, the newest entries go through console_text.js, in slices and for at most
//   CLEAN_WAIT, so that a flood never holds the worker (#11213 F1).
//   Only the page's own script contexts count, of frames and workers page_read could read. The read ends at the
//   window, at a navigation ("navigated"), after MAX_EVENTS ("flood"), or as an error at a stop or a detach; each end
//   turns off what the read turned on and frees the turn. src/pages_console.rs checks and cleans the reply again.
//   With `reload` it drops what Chrome replayed, reloads the page through reload_gate.js, which never sends a form
//   again, and reads the new document from its load on; `document` then names the new one.
//   Never sent: Runtime.discardConsoleEntries (it clears the shared store), or anything outside ALLOWED;
//   the commands of a reload are sent by reload_gate.js only.
//   Not covered: a request that failed before the read, a failed load of a child frame's own document, WebSockets.
// Needs header_masks.js, reload_gate.js, netcapture.js and console_text.js. Top-level code touches no `chrome` API.
// Test: tests/js/console_read.test.mjs, tests/js/console_read_stop.test.mjs, console_read_flood.test.mjs,
//   tests/js/console_reload.test.mjs; real Chromium in
//   tests/extension/test_console_read.mjs.
globalThis.TrustyConsoleRead = (() => {
  const {opened, follow, unfollow, exceptionClass} = globalThis.TrustyNetCapture;
  const {clean, cleanUrl, MAX_TEXT, MAX_RAW} = globalThis.TrustyConsoleText;
  // Control 12: the fixed ceilings; the broker has the same ones.
  const MAX_WINDOW = 30000, MAX_ENTRIES = 200, MAX_STACK = 20, MAX_REPLY = 64 * 1024, MAX_BUFFER = 1024 * 1024;
  // The buffer's parts, in bytes; `requests` holds the addresses of requests that have not failed.
  const SHARE = {script_errors:MAX_BUFFER / 4, console:MAX_BUFFER / 2, failed_requests:MAX_BUFFER / 8, requests:MAX_BUFFER / 8};
  // The clean-up runs in slices of this much raw text, and what it has not reached after CLEAN_WAIT is left out (#11213 F1).
  const SLICE = 64 * 1024, CLEAN_WAIT = 1000;
  // After the page's contexts are cleared, how long the read waits for the navigation that names the next document.
  const NAME_WAIT = 250;
  // Chromium names no loader for some requests, such as a worker's main script, which carries its maker's frame ID.
  const loaderOf = id => typeof id === "string" ? id : "";
  const MAX_EVENTS = 10000, MAX_ORIGINS = 20;
  // Control 22: V8 13.8 is the first that runs no own accessor of a logged error to describe it. It may still run an
  //   inherited getter and a page-defined Error.prepareStackTrace: accepted, since the page gets no more rights (DOC-97 4.8.2).
  const CHROME_SINCE = 138;
  const TOO_OLD = `This Chrome could run a logged error's own code while it describes the error. Update Chrome to version ${CHROME_SINCE} or later`;
  // How long Chrome may take to turn the read on, a child to replay its messages, and the teardown to be answered.
  const START_WAIT = 5000, CHILD_WAIT = 1000, END_WAIT = 1000;
  // How long the server may take to answer a reload that was let go; the window starts when the new page shows.
  const LOAD_WAIT = 5000;
  // Control 17; a reload's own commands are in reload_gate.js. A read of a tab with active header rules also renews their service-worker bypass (emulation.js).
  const ALLOWED = ["Runtime.enable", "Runtime.disable", "Network.enable", "Network.disable", "Page.enable",
    "Page.disable", "Target.setAutoAttach", "Target.detachFromTarget"];
  const KINDS = ["script_errors", "failed_requests", "console"]; // What stays when the reply is full, first to last.
  const LEVELS = ["log", "debug", "info", "error", "warning", "dir", "dirxml", "table", "trace", "assert",
    "startGroup", "startGroupCollapsed", "count", "timeEnd"];
  const METHODS = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
  const ERRORS = ["failed", "aborted", "timed_out", "access_denied", "connection_refused", "connection_reset",
    "connection_closed", "connection_failed", "connection_timed_out", "name_not_resolved", "address_unreachable",
    "internet_disconnected", "network_changed", "blocked_by_client", "blocked_by_response", "blocked_by_orb",
    "too_many_redirects", "empty_response", "invalid_response", "unsafe_port", "unknown_url_scheme"];
  const ATTACH = {autoAttach:true, waitForDebuggerOnStart:false, flatten:true};
  const spec = {reload:v => typeof v === "boolean", window_ms:v => Number.isInteger(v) && v >= 0 && v <= MAX_WINDOW,
    max_entries:v => Number.isInteger(v) && v >= 1 && v <= MAX_ENTRIES};
  const refuse = (error, fields = {}) => Object.assign(new Error(error), {fields});
  const encoder = new TextEncoder();
  const size = value => encoder.encode(JSON.stringify(value)).length;
  // command -> its run, from before its first wait (control 16); every run under way.
  const runs = new WeakMap(), open = new Set();

  // Control 19: Chrome's error as one word of a fixed list, never its text.
  function errorOf(p) {
    if (p.corsErrorStatus) return "cors";
    if (p.blockedReason) return "blocked";
    const name = String(p.errorText ?? "").replace(/^net::ERR_/, "").toLowerCase();
    if (name.startsWith("cert_")) return "certificate";
    if (name.startsWith("ssl_")) return "tls";
    return ERRORS.includes(name) ? name : "other";
  }
  // Control 5: a logged value as text; an object only by a fixed label, and only an error by its description.
  function argument(a) {
    if (a?.type === "string") return String(a.value ?? "");
    if (["number", "bigint"].includes(a?.type)) return String(a.unserializableValue ?? a.value ?? "");
    if (["boolean", "undefined"].includes(a?.type)) return String(a.value);
    if (a?.type === "function") return "[function]";
    if (a?.type !== "object") return "[other]";
    if (a.subtype === "null") return "null";
    if (a.subtype === "error") return String(a.description ?? "[error]");
    return a.subtype === "array" ? "[array]" : a.subtype === undefined ? "[object]" : "[other]";
  }
  const originOf = text => { try { return new URL(text).origin; } catch { return "null"; } };

  // What one read keeps. `judge(origin)` answers whether page_read could read that origin.
  //   A `place` is one frame document or one worker: its verdict, its counts, and its entries while it has none.
  function buffer(req, began, top, masks, judge) {
    const places = new Set(), contexts = new Map(), frames = new Map(), shown = [], workers = new Map();
    // loader id -> the requests of the document it made: {one, known}; `known`: the sessions a navigation named it in.
    const loaders = new Map();
    const requests = new Map();
    // Each part of the buffer: raw entries, oldest first from `head` on; a dead one has left its place already.
    const parts = Object.fromEntries(Object.keys(SHARE).map(kind => [kind, {list:[], head:0, used:0}]));
    const strangers = new Set(), judging = [];
    let serial = 0, foreign = 0;
    function place(kind) {
      const one = {kind, verdict:null, origin:null, held:{script_errors:[], console:[], failed_requests:[]}, counts:{script_errors:0, console:0, failed_requests:0}};
      places.add(one);
      return one;
    }
    // Control 11. An origin like the document's own is as readable as the document.
    function decide(one, origin) {
      one.origin = origin;
      const done = ok => {
        one.verdict = ok;
        if (!ok) for (const kind of KINDS) for (const e of one.held[kind].splice(0)) drop(e);
      };
      if (origin === top) done(true);
      else if (!/^https?:\/\//.test(origin)) done(false);
      else judging.push(judge(origin).then(ok => done(ok === true), () => done(false)));
    }
    // An entry leaves whole, never a part of its text; the counts still have it.
    function drop(e) {
      if (e.dead) return;
      e.dead = true;
      e.raw = null;
      if (e.part) parts[e.part].used -= e.size;
    }
    // The newest stay. The oldest of the part leave until `size` more fits; false when it never can.
    function hold(part, e) {
      const p = parts[part];
      if (e.size > SHARE[part]) return false;
      while (p.used + e.size > SHARE[part]) drop(p.list[p.head++]);
      if (p.head > 1000) { p.list.splice(0, p.head); p.head = 0; }
      p.used += e.size;
      e.part = part;
      p.list.push(e);
      return true;
    }
    // Control 13: every message of a readable place counts. It is kept raw and cleaned at the end, since cleaning
    //   costs far more than the page's own call and most of a flood is never shown.
    function add(one, kind, raw, size) {
      if (one.verdict === false) return;
      one.counts[kind] += 1;
      const e = {kind, seq:serial++, raw, size}, held = one.held[kind];
      if (!hold(kind, e)) return;
      held.push(e);
      if (held.length > 2 * req.max_entries) { // In one go, so that each message costs the same.
        for (const old of held.splice(0, held.length - req.max_entries)) drop(old);
      }
    }
    // Control 11, for requests: Chrome names no loader with a script context, so a frame's document is what it shows
    //   from one navigation to the next: {one, used, sure, loader}. Its place is judged by its context; a request waits under
    //   its loader until the end, since the event that shows whose loader it is can come after it.
    const slot = (sid, frameId) => `${sid}|${frameId}`;
    function document(sid, frameId) {
      const key = slot(sid, frameId);
      if (!frames.has(key)) renew(key, null);
      return frames.get(key);
    }
    function renew(key, loader) {
      const one = {sid:key.slice(0, key.indexOf("|")), one:null, used:new Set(), sure:true, loader};
      frames.set(key, one);
      shown.push(one);
    }
    function loaded(id, sid = null) {
      if (!loaders.has(id)) loaders.set(id, {one:place("frame"), known:new Set()});
      const l = loaders.get(id);
      if (sid !== null) l.known.add(sid);
      return l.one;
    }
    // Gives each loader's requests to the document that made them; those of a loader in doubt keep no verdict, and so
    //   do those without a loader, since two frames can each have one.
    function resolve() {
      for (const d of shown) {
        const ids = d.loader !== null ? [d.loader] : [...d.used].filter(id => !loaders.get(id)?.known.has(d.sid));
        if (!d.sure || ids.length !== 1 || ids[0] === "" || !loaders.has(ids[0])) continue;
        const from = loaders.get(ids[0]).one, to = d.one;
        if (!to) continue;
        places.delete(from);
        for (const kind of KINDS) to.counts[kind] += from.counts[kind];
        for (const kind of KINDS) to.held[kind].push(...from.held[kind].splice(0));
      }
    }
    // Bytes of a raw text in memory.
    const weight = text => text.length * (/[^\0-\xff]/.test(text) ? 2 : 1);
    // A place as it came. An address of more than MAX_RAW, or past what one message may hold, is dropped whole: null.
    //   Chrome sends each frame its own copy of an equal address; the first is kept for all, as it is counted once.
    function spot(bag, url, line, column) {
      let raw = typeof url === "string" ? url : "";
      const scheme = /^(data|javascript):/i.exec(raw); // Only the scheme is ever shown, and the rest can be long.
      if (scheme) raw = scheme[0];
      if (!bag.urls.has(raw)) {
        const size = raw.length > MAX_RAW ? Infinity : weight(raw), fits = bag.size + size <= SHARE.script_errors;
        if (fits) bag.size += size;
        bag.urls.set(raw, fits ? raw : null);
      }
      return {url:bag.urls.get(raw), line:Number.isInteger(line) ? line + 1 : 0, column:Number.isInteger(column) ? column + 1 : 0};
    }
    function message(one, kind, level, parts, trace, at, timestamp) {
      if (one.verdict === false) return;
      const raw = [], frames = (Array.isArray(trace) ? trace : []).slice(0, MAX_STACK);
      let left = MAX_RAW + 1;
      for (let i = 0; i < parts.length && left >= 0; i++) { raw.push(parts[i]()); left -= raw[i].length + 1; }
      const text = left < 0 ? null : raw.join(" ");
      const bag = {urls:new Map(), size:128 + 48 * frames.length + (text === null ? 0 : weight(text))};
      const source = at && spot(bag, at.url, at.lineNumber, at.columnNumber);
      const stack = frames.map(f => spot(bag, f.url, f.lineNumber, f.columnNumber));
      add(one, kind, {level, text, source:stack[0] ?? source, stack, before_call:timestamp < began}, bag.size);
    }
    // Control 10: only a known context of the page itself; another one is counted once.
    function speaker(sid, id) {
      const key = `${sid}|${id}`, one = contexts.get(key);
      if (!one) strangers.add(key);
      return one;
    }
    const seen = {
      "Runtime.executionContextCreated"(sid, {context = {}}) {
        const worker = workers.get(sid), aux = context.auxData ?? {};
        if (worker ? aux.isDefault === false : aux.isDefault !== true) return;
        const origin = originOf(context.origin), d = worker ? null : document(sid, aux.frameId);
        // A second context of another origin: the frame moved on, and which one a request belongs to is in doubt.
        if (d?.one && d.one.origin !== origin) { d.sure = false; d.mixed = true; }
        const one = worker ?? (d.one?.origin === origin ? d.one : place("frame"));
        contexts.set(`${sid}|${context.id}`, one);
        if (d) { d.one ??= one; one.shown = d; }
        if (one.origin === null) decide(one, origin);
      },
      // Its document may be gone. A navigation says so and names the next one; without it nothing more is sure.
      "Runtime.executionContextDestroyed"(sid, p) {
        const key = `${sid}|${p.executionContextId}`, one = contexts.get(key);
        contexts.delete(key);
        if (one?.shown) one.shown.sure = false;
      },
      "Page.frameNavigated"(sid, {frame = {}}) { leave(sid, frame.id, loaderOf(frame.loaderId)); },
      "Page.frameDetached"(sid, {frameId}) { leave(sid, frameId, null); },
      "Runtime.consoleAPICalled"(sid, p) {
        if (["clear", "endGroup"].includes(p.type)) return; // They carry no message.
        const one = speaker(sid, p.executionContextId);
        if (one) message(one, "console", LEVELS.includes(p.type) ? p.type : "other",
          (Array.isArray(p.args) ? p.args : []).map(a => () => argument(a)), p.stackTrace?.callFrames, null, p.timestamp);
      },
      "Runtime.exceptionThrown"(sid, p) {
        const d = p.exceptionDetails ?? {}, one = speaker(sid, d.executionContextId);
        if (one) message(one, "script_errors", "error",
          [() => String(d.text ?? ""), ...(d.exception ? [() => argument(d.exception)] : [])], d.stackTrace?.callFrames,
          d, p.timestamp);
      },
      // Control 19: the entry's parts are taken here; headers and post data are never kept.
      "Network.requestWillBeSent"(sid, p) {
        const key = `${sid}|${p.requestId}`, url = String(p.request?.url ?? "");
        if (!/^https?:\/\//i.test(url)) return;
        // The document a frame is about to show is no part of the one it shows.
        const loading = p.type === "Document", loader = loaderOf(p.loaderId);
        const one = workers.get(sid) ?? loaded(loader, loading ? sid : null);
        if (!workers.has(sid) && !loading && loader !== "") document(sid, p.frameId).used.add(loader);
        if (requests.has(key)) drop(requests.get(key));
        const size = 128 + (url.length > MAX_RAW ? 0 : weight(url)), method = String(p.request.method).slice(0, 8).toUpperCase();
        const r = {one, size, raw:url.length > MAX_RAW ? null : url, method:METHODS.includes(method) ? method : "OTHER"};
        hold("requests", r); // The oldest lose their address first; one that then fails is still listed.
        requests.set(key, r);
      },
      "Network.responseReceived"(sid, p) {
        const status = p.response?.status;
        if (Number.isInteger(status) && status >= 400 && status <= 999) failed(`${sid}|${p.requestId}`, {status, error:null});
      },
      "Network.loadingFailed"(sid, p) {
        const key = `${sid}|${p.requestId}`;
        if (p.canceled === true) forget(key); else failed(key, {status:null, error:errorOf(p)});
      },
      "Network.loadingFinished"(sid, p) { forget(`${sid}|${p.requestId}`); },
    };
    // The frame's document ends here, so what was in doubt about it is not any more.
    function leave(sid, frameId, loader) {
      const key = slot(sid, frameId), last = frames.get(key);
      if (last && !last.mixed) last.sure = true;
      if (loader !== null) loaded(loader, sid);
      renew(key, loader);
    }
    function failed(key, how) {
      const r = requests.get(key), url = r?.raw ?? null;
      forget(key); // A failed status and a failed load of one request are one entry.
      if (r) add(r.one, "failed_requests", {method:r.method, url, ...how}, url === null ? 128 : r.size);
    }
    function forget(key) {
      const r = requests.get(key);
      requests.delete(key);
      if (r) drop(r);
    }
    // Why: cleaning one text of 64 KB takes long enough to hold up Cancel, timers and other tabs (#11213 F1).
    // What: `breathe(n)` counts n bytes of raw text and gives the thread free after each SLICE; `rest` ends the read
    //   when it was stopped by then. `tidy` is one entry cleaned; an address is cleaned once.
    let spent = 0;
    const known = new Map();
    async function breathe(n, rest) {
      if ((spent += n) < SLICE) return;
      spent = 0;
      await rest();
    }
    async function address(raw, rest) {
      if (raw === null) return null;
      if (!known.has(raw)) {
        await breathe(raw.length, rest);
        known.set(raw, cleanUrl(raw, masks)?.slice(0, MAX_TEXT) ?? null);
      }
      return known.get(raw);
    }
    async function tidy({kind, raw}, rest) {
      if (kind === "failed_requests") return {cut:false, entry:{...raw, url:await address(raw.url, rest)}};
      await breathe(raw.text?.length ?? 0, rest);
      const text = raw.text === null ? null : clean(raw.text, MAX_TEXT, masks);
      const at = async place => place && {...place, url:await address(place.url, rest)};
      const stack = [];
      for (const place of raw.stack) stack.push(await at(place));
      return {cut:text?.cut === true, entry:{...raw, text:text?.text ?? null, source:await at(raw.source), stack}};
    }
    // The reply's lists and counts. The kinds fill it in KINDS order, each from its newest entry back, until the
    //   entries, the bytes or CLEAN_WAIT run out; each list is in the order of the events.
    async function result(rest) {
      resolve();
      const counts = {script_errors:0, console:0, failed_requests:0}, lists = {script_errors:[], console:[], failed_requests:[]};
      const read = [...places].filter(one => one.verdict === true), unread = kind => [...places].filter(one => one.kind === kind &&
        (one.verdict === false || (one.verdict === null && Object.values(one.counts).some(n => n > 0)))).length;
      for (const one of read) for (const kind of KINDS) counts[kind] += one.counts[kind];
      const until = Date.now() + CLEAN_WAIT;
      let left = req.max_entries, room = MAX_REPLY, cuts = 0;
      for (const kind of KINDS) {
        const newest = read.flatMap(one => one.held[kind].filter(e => !e.dead)).sort((a, b) => b.seq - a.seq);
        for (const e of newest) {
          if (left === 0 || Date.now() > until) break;
          const {cut, entry} = await tidy(e, rest), bytes = size(entry) + 1;
          drop(e);
          if (bytes > room) break;
          left -= 1;
          room -= bytes;
          cuts += cut ? 1 : 0;
          lists[kind].unshift(entry);
        }
      }
      const origins = [...new Set(read.map(one => one.origin).filter(origin => origin !== top))];
      return {counts, texts_cut:cuts, ...lists, frame_origins:origins.slice(0, MAX_ORIGINS),
        not_read:{frames:unread("frame"), workers:unread("worker") + foreign, contexts:strangers.size}};
    }
    return {seen, result, judged:() => Promise.allSettled(judging),
      worker(sid) { workers.set(sid, place("worker")); }, foreign() { foreign += 1; },
      cleared(sid) {
        for (const key of [...contexts.keys()]) if (key.startsWith(`${sid}|`)) contexts.delete(key);
        for (const [key, d] of frames) if (key.startsWith(`${sid}|`)) d.sure = false;
      },
      // Forgets what scripts have said so far; the requests stay.
      unsaid() {
        strangers.clear();
        for (const one of places) for (const kind of ["script_errors", "console"]) {
          one.counts[kind] = 0;
          for (const e of one.held[kind].splice(0)) drop(e);
        }
      }};
  }

  // Control 18: Chrome's own text never leaves in an error.
  function named(error, tab, step) {
    if (error?.fields) {
      const {cause, ...fields} = error.fields;
      return refuse(error.message, error.message === "ReloadRefused" ? error.fields : fields); // Its cause is our word.
    }
    return refuse("BrowserDisconnected", {tab, reason:"worker_exception", site:`console.${step}`, exception:exceptionClass(error)});
  }
  async function read(req, deps) {
    const run = runs.get(req) ?? begin(req);
    let step = "probe";
    try { return await recorded(run, req, deps, now => { step = now; }); } catch (error) {
      throw named(error, req.tab, step);
    } finally {
      run.masks?.end();
      end(req);
    }
  }
  // Why: a user who presses Cancel, a revoked grant and a lost link must free the tab within 2 s, also when Chrome
  //   answers nothing. What: `run.over` (netcapture.js `opened`) ends each wait before the teardown and END_WAIT the
  //   teardown's own; every command still goes out, in its order, before the turn is free.
  // Test: tests/js/console_read_stop.test.mjs.
  async function recorded(run, req, deps, at) {
    const tabId = req.tab, began = Date.now();
    const lost = (reason, site) => refuse("BrowserDisconnected", {tab:tabId, reason, site});
    const halted = () => { if (run.stopped || deps.stopped?.()) throw lost("read_cancelled", "console.cancel"); };
    const bounded = (promise, ms) => {
      let timer;
      return Promise.race([promise, run.over, new Promise(done => { timer = setTimeout(done, ms); })])
        .finally(() => clearTimeout(timer));
    };
    const looked = async () => {
      const now = await bounded(deps.probe(tabId), START_WAIT);
      halted();
      if (!now) throw lost("start_timeout", "console.probe");
      if (req.document === null || !now.access || now.document !== req.document) {
        throw refuse("DocumentChanged", {tab:tabId, access:now.access, document:now.document});
      }
      return now;
    };
    halted();
    const version = Number(/Chrom(?:e|ium)\/(\d+)/.exec(globalThis.navigator?.userAgent ?? "")?.[1]);
    if (!(version >= CHROME_SINCE)) throw refuse("BrowserTooOld", {tab:tabId, next:TOO_OLD});
    const first = await looked();
    at("claim");
    let turn;
    try { turn = await deps.claim(tabId, run.over); } catch (error) { halted(); throw error; }
    const state = {detached:false, stopped:null, unnamed:false, events:0, attached:{iframe:false, worker:false},
      loading:false, cleared:false, moved:false, document:req.document};
    const masks = run.masks = globalThis.TrustyHeaderMasks.watch(), sessions = new Map(), children = [];
    let finish, failure = null, checked = false;
    const finished = new Promise(done => { finish = done; });
    const empty = () => buffer(req, began, first.origin, masks, deps.granted);
    let box = empty(), gate = null, stale = new Set(), show;
    const shown = new Promise(done => { show = done; }); // The reload's own document is the tab's.
    // Control 17: the one place this file sends a debugger command from.
    const send = async (method, params = {}, sessionId) => {
      if (!ALLOWED.includes(method)) throw new Error("not allowed");
      return chrome.debugger.sendCommand(sessionId ? {tabId, sessionId} : {tabId}, method, params);
    };
    const quiet = (...args) => send(...args).catch(() => {});
    function stop(why) { state.stopped ??= why; finish(); }
    // Why: until the reload's own document shows, the tab still speaks for the one before it (controls 14 and 20).
    // What: true for an event that must not reach the buffer. The new document is the one whose loader the gate saw
    //   start as the reload; its own request comes before it, and its contexts may. A child of the old document can
    //   still speak later, so its session stays out until the end.
    function before(sid, method, p) {
      if (stale.has(sid)) return true;
      if (!state.loading) {
        state.moved ||= !sid && (method === "Runtime.executionContextsCleared" || (method === "Page.frameNavigated" && !p.frame?.parentId));
        return false;
      }
      if (!sid && method === "Page.frameNavigated" && !p.frame?.parentId) {
        if (!gate.loads.has(p.frame?.loaderId)) {
          state.moved = true; // Another page took the tab first; what the reload shows is that page's.
          return false;
        }
        state.loading = false;
        stale = new Set(sessions.keys());
        box.seen[method](sid, p);
        show();
        return true;
      }
      if (!sid && method === "Runtime.executionContextsCleared") {
        if (!gate.sent) return false; // Not the reload's: the lease's document is gone, and the read ends.
        state.cleared = true;
        box.cleared(sid);
        box.unsaid(); // The contexts of the reload's document come after the last of these.
        return true;
      }
      if (method === "Target.attachedToTarget" || method === "Target.detachedFromTarget") return false;
      return sid !== "" || !(gate.loads.has(p.requestId) || (state.cleared && method.startsWith("Runtime.")));
    }
    function onEvent(source, method, p = {}) {
      if (source.tabId !== tabId) return;
      if (gate?.on) gate.gated(source.sessionId, method, p); // A stopped read still aborts its reload.
      if (run.stopped) return;
      const sid = source.sessionId ?? "";
      if (before(sid, method, p)) return;
      // Control 20: nothing after the end of the lease's document, but the loader of the next one (control 11): a
      //   request it made may have come already, and must not count as the lease's.
      if (!sid && method === "Page.frameNavigated" && !p.frame?.parentId && [null, "navigated"].includes(state.stopped)) {
        box.seen[method](sid, p);
        state.unnamed = false;
        return stop("navigated");
      }
      if (state.stopped) return;
      if (!sid && method === "Runtime.executionContextsCleared") {
        state.stopped = "navigated";
        state.unnamed = true;
        setTimeout(finish, NAME_WAIT);
        return;
      }
      if (++state.events > MAX_EVENTS) return stop("flood");
      if (method === "Target.attachedToTarget") {
        const type = p.targetInfo?.type;
        if (type !== "iframe" && type !== "worker") { // Service and shared workers belong to no single tab.
          box.foreign();
          void quiet("Target.detachFromTarget", {sessionId:p.sessionId}, sid || undefined);
          return;
        }
        state.attached[type] = true;
        sessions.set(p.sessionId, sid || undefined);
        if (type === "worker") box.worker(p.sessionId);
        if (type === "iframe") void quiet("Page.enable", {}, p.sessionId); // Its frames' navigations.
        void quiet("Network.enable", {}, p.sessionId);
        void quiet("Target.setAutoAttach", ATTACH, p.sessionId);
        children.push(quiet("Runtime.enable", {}, p.sessionId));
      } else if (method === "Target.detachedFromTarget") sessions.delete(p.sessionId);
      else if (method === "Runtime.executionContextsCleared") box.cleared(sid);
      else if (Object.hasOwn(box.seen, method)) box.seen[method](sid, p);
    }
    const onDetach = source => { if (source.tabId === tabId) { state.detached = true; finish(); } };
    try {
      follow(run);
      chrome.debugger.onEvent.addListener(onEvent);
      chrome.debugger.onDetach.addListener(onDetach);
      at("enable");
      const ready = (async () => {
        for (const go of [() => send("Page.enable"), () => send("Network.enable"), () => deps.bypass(tabId),
          () => send("Target.setAutoAttach", ATTACH), () => send("Runtime.enable")]) {
          if (run.stopped || run.lost || state.detached || state.stopped) return true;
          await go();
        }
        return true;
      })();
      ready.catch(() => {});
      const on = await bounded(Promise.race([ready, finished]), START_WAIT);
      if (!run.stopped && !run.lost && !state.detached && !state.stopped) {
        if (on !== true) throw lost("start_timeout", "console.enable");
        await looked(); // The tab may have moved on while this read waited for its turn.
        checked = state.stopped === null;
        if (checked) {
          const looking = req.reload ? await reloaded() : null;
          at("record");
          await bounded(Promise.allSettled(children), CHILD_WAIT);
          await bounded(finished, req.window_ms);
          await bounded(box.judged(), CHILD_WAIT);
          if (looking) { at("reload"); checked = await looking() && !state.loading; }
        }
      }
    } catch (error) { failure = error; } finally {
      state.stopped ??= "window";
      try {
        chrome.debugger.onEvent.removeListener(onEvent);
        chrome.debugger.onDetach.removeListener(onDetach);
        unfollow(run);
        // An attachment another command replaced is not ours to turn off.
        if (!state.detached && !run.lost) {
          if (gate?.armed) await gate.ungate();
          await teardown();
        }
      } finally {
        gate?.end();
        if (gate && run.left) await globalThis.TrustyReloadGate.within(run.left, 1500); // As a capture: the next user attaches after it.
        await turn.release(turn.own && !run.lost);
      }
    }
    // Control 14. Why: only the gate knows whether a reload sends a form again, so a page it refuses stays as it is.
    // What: starts an empty buffer, reloads through the gate, which throws ReloadRefused, and waits for the new document.
    //   Answers the check to make after the window: that the tab showed that one document, which page_read could read,
    //   from the reload to the check. Chrome looks at a page only once it is parsed, so the look runs beside the window.
    //   #14938: Chrome can name the document before a look finds it, so a look that failed or found the old one is made
    //   once more after the window; both share START_WAIT, and none goes out after that, a move, a stop or a detach.
    //   Neither look sees a move that Chrome has not reported yet.
    // Test: tests/js/console_reload.test.mjs.
    async function reloaded() {
      at("reload");
      gate = globalThis.TrustyReloadGate.create({tabId, run, state, headers:deps.headers, word:"read"});
      box = empty();
      state.events = 0;
      state.loading = true;
      state.attached = {iframe:false, worker:false};
      const over = () => run.stopped || run.lost || state.detached;
      await gate.arm().catch(error => { if (!state.stopped) throw error; });
      // Nothing waits between this look and the command. A move that Chrome has not reported yet is not seen here.
      if (over() || state.stopped) return async () => false;
      gate.reload();
      await gate.judged();
      if (over()) return async () => false;
      await bounded(Promise.race([shown, finished]), LOAD_WAIT);
      if (state.loading && !over() && !state.stopped) throw lost("start_timeout", "console.reload");
      let good = false;
      const look = () => deps.probe(tabId).then(now => {
        good = !state.moved && now.access === true && now.document !== req.document;
        if (good) state.document = now.document;
      }, () => {});
      const first = look();
      return async () => {
        let waiting = true;
        const again = () => waiting && !good && !state.moved && !over() ? look() : null;
        if (!state.moved) await bounded(first.then(again), START_WAIT);
        waiting = false;
        return good;
      };
    }
    // Control 15: sent together, since Chrome runs them in order whether or not it answers.
    async function teardown() {
      const sent = [quiet("Runtime.disable")];
      for (const [sessionId, parent] of sessions) {
        sent.push(quiet("Runtime.disable", {}, sessionId), quiet("Network.disable", {}, sessionId), quiet("Page.disable", {}, sessionId),
          quiet("Target.detachFromTarget", {sessionId}, parent));
      }
      sent.push(quiet("Target.setAutoAttach", {...ATTACH, autoAttach:false}));
      if (!deps.headers(tabId)) sent.push(quiet("Network.disable")); // Active header rules keep it on (#14102).
      sent.push(quiet("Page.disable"));
      let timer;
      await Promise.race([Promise.allSettled(sent), new Promise(done => { timer = setTimeout(done, END_WAIT); }),
        ...(gate ? [run.late] : [])]); // The gate used a part of a stop's time already.
      clearTimeout(timer);
    }
    // A detach is an error, never an empty result.
    if (state.detached) throw lost("debugger_detached", "console.detach");
    if (run.lost) throw lost("debugger_lost", "console.lost");
    halted();
    if (failure) throw failure;
    // Control 20: until the check passed, what Chrome sent may be another document's, whatever ended the read.
    if (!checked) {
      const now = await bounded(deps.probe(tabId).catch(() => null), END_WAIT);
      halted();
      throw refuse("DocumentChanged", {tab:tabId, access:now?.access === true, document:now?.document ?? null});
    }
    if (state.unnamed) box.cleared(""); // The next document's requests cannot be told from the lease's.
    const rest = async () => { await new Promise(done => setTimeout(done, 0)); halted(); }; // Queued work ends at a stop.
    return {document:state.document, reloaded:req.reload, stopped:state.stopped, frames_attached:state.attached.iframe,
      workers_attached:state.attached.worker, ...await box.result(rest)};
  }

  // Control 16: pages.js begins a read before the command's first wait, so a stop finds it from then on.
  function begin(req) {
    const run = opened(req);
    runs.set(req, run);
    open.add(run);
    return run;
  }
  function end(req) { open.delete(runs.get(req)); }
  function drop(which) {
    const found = [...open].filter(which);
    for (const run of found) run.stop();
    return found.length;
  }
  return {spec, read, begin, end,
    cancelGrant:grant => drop(run => run.grant === grant), cancelTab:tab => drop(run => run.tab === tab),
    cancelRead:(grant, tab) => drop(run => run.grant === grant && run.tab === tab), cancelAll:() => drop(() => true)};
})();
