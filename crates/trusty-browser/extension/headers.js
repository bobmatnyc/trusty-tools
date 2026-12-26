// Extra request headers for one tab and one exact origin, `page_headers` (#14102; contract: src/headers.rs).
// Why: a preview site may accept a test identity only through a request header. Its value is a secret, so it must
//   reach that origin only, and end with whatever set it.
// What: {tab, origin, headers:[{name, value}]} replaces the tab's set by declarativeNetRequest session rules;
//   {tab, origin:null, headers:[]} clears it, with or without a grant row. The answer is {active: count}. Rules
//   act while this worker is stopped and survive its reload, so they are removed on a clear, a closed tab, a
//   grant's end, a lost native port and a detached debugger, and `ready` removes leftovers before each port
//   opens. Sets, clears and those removals of one tab run through one queue and never overlap; a set whose
//   port or grant ended is refused, or removed again. A debugger attachment held in emulation.js keeps the page's
//   service worker from answering in place of the network. A failure is a fixed code only: never Chrome's text, a
//   name or a value, and nothing is logged.
//   A tab is marked from just before Chrome is asked to add its rules until a removal is confirmed. While its set is
//   not in force as answered, `free` refuses every page op on it, whichever session asks, and tries the removal again
//   (#14102 N1). A mark holds the tab id and rule ids only. It is kept in local storage, so it outlives the port,
//   this worker, an extension reload and the broker.
// Not covered: a shared worker's fetch, a WebSocket. `topDomains` and `initiatorDomains` match a host with its
//   subdomains and every port, so a page there can make the target receive the headers.
//   worker.js calls `retry` once a minute, so late rules also go when nobody asks for the tab.
// Test: tests/extension/test_headers.mjs, test_headers_unconfirmed.mjs; real Chromium: tests/extension/test_headers_live.mjs.
globalThis.TrustyHeaders = (() => {
  // The broker stops waiting after 8 s and then drops the whole connection, so an answer leaves before that.
  const ANSWER_MS = 7000, RETRY_MS = 1000;
  // Longest a page op waits for a marked tab; its own work still has to fit into the broker's 8 s.
  const FREE_MS = 3000;
  const MARKS = "header_tabs";
  const TOP_DOMAINS_SINCE = 145;
  const OTHER_TYPES = ["sub_frame", "stylesheet", "script", "image", "font", "object", "xmlhttprequest", "ping",
    "csp_report", "media", "websocket", "webtransport", "webbundle", "other"];
  const refuse = (error, fields = {}) => Object.assign(new Error(error), {fields});
  // tab -> {grant} of the set in force; jobs: the sets under way; tails: each tab's queue.
  const active = new Map(), jobs = new Set(), tails = new Map();
  // marks: tab -> {ids, live, open}. ids: the rules of its last set; live: that set is in force, as Chrome answered;
  //   open: Chrome has not answered the set and has not listed it, so it can still apply. trying: tab -> the
  //   removal under way.
  const marks = new Map(), trying = new Map();
  let nextRule = 1, swept = null, loaded = false;

  function exact(origin) {
    if (typeof origin !== "string") return false;
    let url;
    try { url = new URL(origin); } catch { return false; }
    // A URL host may hold `*`, which chrome.permissions reads as a wildcard.
    return url.origin === origin && /^[a-z0-9._-]+$/.test(url.hostname) && (url.protocol === "https:" ||
      (url.protocol === "http:" && ["127.0.0.1", "localhost"].includes(url.hostname)));
  }
  const header = h => h !== null && typeof h === "object" && Object.keys(h).length === 2 &&
    typeof h.name === "string" && /^[!#$%&'*+.^_`|~0-9A-Za-z-]{1,64}$/.test(h.name) &&
    typeof h.value === "string" && /^[\x20-\x7e]{1,8192}$/.test(h.value);
  const spec = {origin:v => v === null || exact(v),
    headers:v => Array.isArray(v) && v.length <= 4 && v.every(header)};

  function supported() {
    const version = Number(/Chrom(?:e|ium)\/(\d+)/.exec(globalThis.navigator?.userAgent ?? "")?.[1]);
    return version >= TOP_DOMAINS_SINCE && typeof chrome.declarativeNetRequest?.updateSessionRules === "function";
  }
  function rulesFor(tab, origin, headers) {
    const host = new URL(origin).hostname;
    const action = {type:"modifyHeaders",
      requestHeaders:headers.map(h => ({header:h.name, operation:"set", value:h.value}))};
    const scope = {tabIds:[tab], regexFilter:"^" + origin.replace(/[.*+?^${}()|[\]\\/-]/g, "\\$&") + "\\/"};
    return [
      {id:nextRule++, action, condition:{...scope, resourceTypes:["main_frame"]}},
      // Both filters: each keeps the header from a frame the other lets through.
      {id:nextRule++, action, condition:{...scope, resourceTypes:OTHER_TYPES, topDomains:[host], initiatorDomains:[host]}},
    ];
  }
  // Chrome's session rules. One change applies once, so a set that is listed cannot apply later.
  async function listed() {
    const rules = await chrome.declarativeNetRequest.getSessionRules();
    for (const mark of marks.values()) if (rules.some(r => mark.ids.includes(r.id))) mark.open = false;
    return rules;
  }
  async function ruleIds(tab) {
    return (await listed()).filter(r => r.condition?.tabIds?.includes(tab)).map(r => r.id);
  }

  // The marks an earlier run of this worker left. Not read is not empty: a failure keeps the port closed.
  async function load() {
    if (loaded) return;
    const {[MARKS]:stored} = await chrome.storage.local.get(MARKS);
    if (loaded) return; // An earlier, slower call finished meanwhile.
    for (const [tab, ids] of Object.entries(stored ?? {})) {
      marks.set(Number(tab), {ids, live:false, open:false});
      nextRule = Math.max(nextRule, ...ids.map(id => id + 1)); // Its set can still be on its way to Chrome.
    }
    loaded = true;
  }
  const save = async () =>
    chrome.storage.local.set({[MARKS]:Object.fromEntries([...marks].map(([tab, mark]) => [tab, mark.ids]))});
  // Drops `mark`, or puts `older` back. A failed write leaves a mark that the next worker clears again.
  function unmark(tab, mark, older) {
    if (!mark || marks.get(tab) !== mark) return;
    if (older) marks.set(tab, older); else marks.delete(tab);
    void save().catch(() => {});
  }
  // Drops the marks of tabs that closed while no worker ran. Any other error of Chrome keeps the mark.
  async function prune() {
    for (const [tab, mark] of [...marks]) {
      try { await chrome.tabs.get(tab); } catch (error) {
        if (/^No tab with id/.test(error?.message)) unmark(tab, mark);
      }
    }
  }
  const blocked = tab => marks.has(tab) && !marks.get(tab).live;
  const stuck = tab => refuse("HeadersFailed", {tab,
    cause:"Extra request headers set earlier on this tab are not confirmed as removed, so no session can use the tab",
    next:"Retry browser_select: each try checks the tab and, once Chrome has answered or listed the earlier set, " +
      "removes the headers again. The tab is free once Chrome confirms the removal. " +
      "Closing the tab by hand also ends this; another tab works meanwhile"});

  // Runs `task` after everything queued for `tab` before it.
  function queued(tab, task) {
    const step = (tails.get(tab) ?? Promise.resolve()).then(task);
    const tail = step.catch(() => {}).then(() => { if (tails.get(tab) === tail) tails.delete(tab); });
    tails.set(tab, tail);
    return step;
  }
  // `promise`, or the refusal `late()` names once `ms` have passed.
  function bounded(promise, ms, late) {
    let timer;
    const bound = new Promise((_, reject) => { timer = setTimeout(() => reject(late()), ms); });
    return Promise.race([promise, bound]).finally(() => clearTimeout(timer));
  }
  // Removes the tab's rules, then what stood for them. Call it only inside the tab's queue.
  // Why: a set Chrome never answered can apply after a removal that found nothing (#14102 N1).
  // What: confirmed means that Chrome answered a removal which names the mark's rules, and lists none of the tab.
  //   A set still `open` is not removed yet: `install` strips it once Chrome answers. Every other end throws and
  //   keeps the mark; `waits` says that trying again at once is no use. A set of an earlier worker has no `open`:
  //   there Chrome's own order counts, which applies one change of an extension after the other.
  // Test: tests/extension/test_headers_unconfirmed.mjs; the order: test_headers_live.mjs.
  async function strip(tab) {
    const mark = marks.get(tab), run = {over:false};
    if (mark) mark.live = false;
    const unconfirmed = waits => Object.assign(refuse("HeadersFailed", {tab}), {waits});
    const remove = async () => {
      if (chrome.declarativeNetRequest) {
        const found = await ruleIds(tab);
        if (run.over || mark?.open) throw unconfirmed(true);
        const removeRuleIds = [...new Set([...found, ...(mark?.ids ?? [])])];
        if (removeRuleIds.length > 0) {
          await chrome.declarativeNetRequest.updateSessionRules({removeRuleIds});
          if ((await ruleIds(tab)).length > 0) throw unconfirmed(false);
        }
      }
      if (run.over) throw unconfirmed(true);
      unmark(tab, mark);
      forget(tab);
    };
    await bounded(remove(), ANSWER_MS, () => { run.over = true; return unconfirmed(true); });
  }
  function forget(tab) {
    active.delete(tab);
    TrustyHeaderMasks.remove(tab);
    void TrustyEmulation.releaseHeaders(tab);
  }
  // Why: a removal of our own that fails must not leave the headers in force.
  // What: strips the tab in its queue while its set still answers `due`, again after RETRY_MS on a failure.
  function cleanup(tab, due = () => true) {
    return queued(tab, async () => {
      while (active.has(tab) && due(active.get(tab))) {
        try { await strip(tab); } catch (error) {
          if (error.waits) return; // The set's answer, the next page op, alarm or port tries again.
          await new Promise(done => setTimeout(done, RETRY_MS));
        }
      }
    });
  }
  // One removal for a marked tab, in its queue; the callers that come meanwhile share it.
  function attempt(tab) {
    if (!trying.has(tab)) {
      trying.set(tab, queued(tab, async () => { if (blocked(tab)) await strip(tab); })
        .finally(() => trying.delete(tab)));
    }
    return trying.get(tab);
  }
  // Why: a set that applies late, with no answer, would stay in force on a tab nobody asks for (#14102 N1).
  // What: worker.js's alarm calls it each minute, port open or not: one `attempt` per held tab, whatever came of
  //   the earlier ones. It waits for nothing and leaves the connection alone.
  // Test: tests/extension/test_headers_unconfirmed.mjs `rules that apply late go without any session, by the alarm`,
  //   `a retry that fails keeps the hold`, `the first alarm after a long silence of Chrome frees the tab`.
  function retry() {
    for (const tab of marks.keys()) if (blocked(tab)) attempt(tab).catch(() => {});
  }
  // Why: an earlier set on the tab can still apply, and its headers would go with this op's requests (#14102 N1).
  // What: at once for a tab without such a set. Otherwise one removal, shared by the ops that wait for it, and
  //   `stuck` when it is not confirmed within FREE_MS.
  // Test: tests/extension/test_headers_unconfirmed.mjs `a tab whose set and clear Chrome never answered goes to no
  //   session`, `every page op on an unconfirmed tab is refused`.
  async function free(tab) {
    if (!blocked(tab)) return;
    try { await bounded(attempt(tab), FREE_MS, () => stuck(tab)); } catch { throw stuck(tab); }
  }
  // One command under way. Ended once, by `code`: its `wait`s reject, so a step Chrome never answers frees the
  //   queue for the removal behind it, and no install of it starts.
  function newJob(req, late) {
    const job = {tab:req.tab, grant:req.grant, dead:null, late};
    const over = new Promise((_, reject) => {
      job.end = code => { job.dead ??= code; reject(refuse(job.dead, {tab:req.tab})); };
    });
    over.catch(() => {});
    job.wait = step => Promise.race([step, over]);
    return job;
  }
  // Ends the sets under way that `which` picks.
  function kill(which, code) {
    for (const job of jobs) if (which(job)) job.end(code);
  }

  // Why: the port or the grant can end at any wait, and nobody would then remove the rules (#14102 F3, D1).
  // What: one set, inside the tab's queue. Checks that it still stands as the last step before the install and
  //   again after it; after an attempted install every failure removes all rules of the tab.
  // Test: tests/extension/test_headers.mjs `a set whose port or grant ended before the install adds nothing`,
  //   `a port, grant or tab that ends during the install leaves no rule`, `a failed install leaves no rule`.
  async function install(req, job, deps) {
    const {tab, grant} = req;
    const stands = async () => {
      const row = await job.wait(deps.grant(grant));
      if (job.dead || !deps.live()) throw refuse(job.dead ?? "HeadersFailed", {tab});
      if (!row) throw refuse("UnknownGrant", {tab});
      if (row.scope === "tab" && row.tab !== tab) throw refuse("OutOfScope", {tab});
    };
    await stands();
    if (blocked(tab)) throw stuck(tab); // A set before this one in the queue has just gone unanswered.
    try { await job.wait(chrome.tabs.get(tab)); } catch { throw refuse(job.dead ?? "TabNotFound", {tab}); }
    const url = new URL(req.origin);
    if (await job.wait(chrome.permissions.contains({origins:[`${url.protocol}//${url.hostname}/*`]})) !== true) {
      throw refuse("PermissionNeeded", {tab}); // Chrome would accept the rules and never apply them.
    }
    let tried = false;
    const older = marks.get(tab), mark = {ids:[], live:false, open:false};
    try {
      // #12983: a job that ended does not wait for a stalled attach; one that lands later is given back.
      const held = TrustyEmulation.holdForHeaders(tab);
      void held.then(() => job.dead && queued(tab, async () => {
        if (!active.has(tab)) await TrustyEmulation.releaseHeaders(tab);
      })).catch(() => {});
      await job.wait(held);
      const change = {removeRuleIds:await job.wait(ruleIds(tab)), addRules:rulesFor(tab, req.origin, req.headers)};
      TrustyHeaderMasks.add(tab, req.headers.map(h => h.value)); // Before any response can echo one.
      mark.ids = change.addRules.map(rule => rule.id);
      marks.set(tab, mark);
      await job.wait(save()); // Kept before Chrome is asked, or not asked.
      await stands();
      job.late = "HeadersFailed";
      tried = mark.open = true;
      active.set(tab, {grant});
      const sent = (async () => chrome.declarativeNetRequest.updateSessionRules(change))();
      void sent.catch(() => {}).then(() => {
        if (!mark.open) return;
        mark.open = false;
        if (!job.dead) return;
        active.set(tab, {grant}); // A closed tab has none left.
        void cleanup(tab);
      });
      await job.wait(sent);
      await stands();
      mark.live = true;
      return {active:req.headers.length};
    } catch (error) {
      if (tried) await strip(tab).catch(() => { void cleanup(tab); });
      else {
        unmark(tab, mark, older); // Chrome was not asked.
        if (!active.has(tab)) forget(tab);
      }
      throw error;
    }
  }
  // Runs one checked command. `deps` is {identity, grant, live}; `live()` is false once the port it came on is gone.
  async function command(req, deps) {
    const {tab} = req, clear = req.origin === null;
    const names = new Set(req.headers.map(h => h.name.toLowerCase()));
    if (clear !== (req.headers.length === 0) || names.size !== req.headers.length) throw refuse("InvalidRequest");
    if (!clear && !supported()) throw refuse("HeadersUnsupported", {tab});
    if (!clear && blocked(tab)) await free(tab);
    const job = newJob(req, clear ? "HeadersFailed" : "DebuggerBusy");
    if (!clear) jobs.add(job);
    // Queued before any wait, so the commands of a tab run in arrival order.
    const work = queued(tab, async () => {
      if (await job.wait(deps.identity()) !== req.email) throw refuse("ProfileMismatch", {tab});
      if (!clear) return install(req, job, deps);
      await strip(tab); // #14102 F4: no grant row is asked for.
      return {active:0};
    });
    try {
      return await bounded(work, ANSWER_MS, () => { job.end(job.late); return refuse(job.dead, {tab}); });
    } catch (error) {
      throw error?.fields ? error : refuse("HeadersFailed", {tab}); // Never Chrome's text.
    } finally { jobs.delete(job); }
  }

  // Why: rules outlive the worker that set them, and a rule change Chrome never answers blocks its tab's queue
  //   (#14102). So this check runs outside every queue.
  // What: reads the marks, then removes every session rule, all of them ours, and resolves once Chrome lists none;
  //   one check serves until the port is lost. A failure rejects with fixed text and the next call tries again. worker.js awaits it before
  //   each connect. A check past its time (`run.over`) starts no removal, and an id is never given twice in one
  //   worker run, so a late removal cannot reach a newer set.
  // Test: tests/extension/test_headers.mjs `leftover rules go first at a worker start, before the port opens`,
  //   `a rule change Chrome applied and never answered is gone before the port opens again`,
  //   `removals that keep failing keep the port closed`, `a start cleanup that outlives its bound spares a newer set`,
  //   `a pending set's rule ids are not given to a newer set`.
  async function sweep(run) {
    if (!chrome.declarativeNetRequest) return;
    await load();
    void prune();
    const standing = async () => (await listed()).map(r => r.id);
    const removeRuleIds = await standing();
    nextRule = Math.max(nextRule, ...removeRuleIds.map(id => id + 1));
    if (run.over) throw unswept();
    if (removeRuleIds.length === 0) return;
    await chrome.declarativeNetRequest.updateSessionRules({removeRuleIds});
    if ((await standing()).length > 0) throw unswept();
  }
  const unswept = () => new Error("Header cleanup failed. Retrying…");
  function ready() {
    const run = {over:false};
    return swept ??= bounded(sweep(run), ANSWER_MS, () => { run.over = true; return unswept(); })
      .catch(() => { swept = null; throw unswept(); });
  }
  return {
    spec, command, ready, free, retry,
    // The tab closed; its id is not used again in this browser run.
    async closed(tab) {
      kill(job => job.tab === tab, "TabNotFound");
      await queued(tab, async () => unmark(tab, marks.get(tab)));
      await cleanup(tab);
    },
    // Chrome ended the attachment, and the service-worker bypass with it.
    async detached(tab) {
      kill(job => job.tab === tab, "DebuggerBusy");
      await cleanup(tab);
    },
    // #12983: the user cancelled the tab. `live` goes first, so `free` holds the tab from now on until Chrome
    //   confirms the removal, also when the queue or the removal stalls.
    // Test: tests/extension/test_cancel_headers.mjs.
    async cancelled(tab) {
      if (marks.has(tab)) marks.get(tab).live = false;
      kill(job => job.tab === tab, "UserCancelled");
      await cleanup(tab);
    },
    // Resolves once the grant's rules are gone, or after ANSWER_MS while the removal goes on.
    async ended(grant) {
      const tabs = new Set([...jobs].filter(job => job.grant === grant).map(job => job.tab));
      for (const [tab, set] of active) if (set.grant === grant) tabs.add(tab);
      kill(job => job.grant === grant, "UnknownGrant");
      await bounded(Promise.all([...tabs].map(tab => cleanup(tab, set => set.grant === grant))), ANSWER_MS,
        () => refuse("HeadersFailed")).catch(() => {});
    },
    // The native port is gone, so nobody can send a clear.
    async lost() {
      swept = null; // The next connect checks again: a removal below can fail, or wait for ever.
      const tabs = new Set([...active.keys(), ...[...jobs].map(job => job.tab)]);
      kill(() => true, "HeadersFailed");
      for (const mark of marks.values()) mark.live = false;
      await Promise.all([...tabs].map(tab => cleanup(tab)));
    },
  };
})();
