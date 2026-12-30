// Leased-tab emulation over a held chrome.debugger attachment (#11371).
// Why: Chrome drops CDP emulation overrides when the debugger session detaches, so an emulated tab keeps
//   one attachment until its state returns to the defaults; and no emulation may outlive the lease or the
//   grant that set it.
// What: `apply` sets the whole state of a tab (JavaScript, prefers-color-scheme, viewport) and holds the
//   attachment; the defaults reset the tab and detach. `claim` lets pages.js act() share a held
//   attachment, one user per tab at a time (#12244). `reset`, `resetGrant` and `resetAll` restore the
//   defaults and detach: on the broker's reset, `grant_end`, a command for the tab under another grant,
//   a dropped native port, and (`sweep`) a worker start. Top-level code touches no `chrome` API.
//   #14102: the extra request headers of a tab (headers.js) hold the same attachment, for their service-worker
//   bypass. An entry of `held` names its users, `emulating` and `headers`; the tab detaches once neither is left.
// Test: tests/extension/test_emulation.mjs.
globalThis.TrustyEmulation = (() => {
  const held = new Map();
  // #12244: Chrome refuses a second attach only from the extension that already holds the tab ("Another
  //   debugger is already attached"); DevTools, another extension or a raw CDP client do not block it. Any
  //   other refusal names the page itself, such as a frame of another extension.
  // #12438: ATTACH_WAIT bounds Chrome's answer to an attach, so TURN_WAIT plus it stays under act's 5 s bound.
  // #14546: RESET_WAIT plus the 1 s netcapture.js watchDetach gives a reload to stop ends inside TURN_WAIT. #12983:
  //   it is also shorter than netcapture.js STOP_WAIT, which also bounds an attach whose capture was stopped.
  // Test: tests/js/cancel.test.mjs `a command that comes as a grant ends during a reload gets its turn`.
  const turns = new Map(), TURN_WAIT = 2000, ATTACH_WAIT = 2000, BYPASS_WAIT = 1500, RESET_WAIT = 600, END_WAIT = 500, STOP_WAIT = 800,
    ALREADY = /already attached/i;
  const ours = "another Trusty Browser command on this tab is still running; retry after it returns";
  const DEFAULTS = {javascript:true, color_scheme:null, width:0, height:0};
  const side = v => Number.isInteger(v) && v >= 0 && v <= 10000;
  const spec = {javascript:v => typeof v === "boolean", color_scheme:v => v === null || v === "light" || v === "dark",
    width:side, height:side};
  const refuse = (error, fields = {}) => Object.assign(new Error(error), {fields});
  const plain = s => s.javascript && s.color_scheme === null && s.width === 0 && s.height === 0;
  let listening = false;
  function listen() {
    if (listening || !chrome.debugger?.onDetach) return;
    listening = true;
    // Chrome detached (tab closed, or the user cancelled the debugging bar): the overrides are gone with it.
    // #14102: the service-worker bypass is gone too, so headers.js removes its rules.
    chrome.debugger.onDetach.addListener(source => {
      const entry = held.get(source.tabId);
      held.delete(source.tabId);
      if (entry?.headers) globalThis.TrustyHeaders?.detached(source.tabId);
    });
  }
  async function send(tabId, s, wanted = () => true) {
    const cdp = async (method, params = {}) => {
      if (wanted()) await chrome.debugger.sendCommand({tabId}, method, params);
    };
    await cdp("Emulation.setScriptExecutionDisabled", {value:!s.javascript});
    await cdp("Emulation.setEmulatedMedia", {features:[{name:"prefers-color-scheme", value:s.color_scheme ?? ""}]});
    if (s.width > 0) {
      await cdp("Emulation.setDeviceMetricsOverride", {width:s.width, height:s.height, deviceScaleFactor:0, mobile:false});
    } else await cdp("Emulation.clearDeviceMetricsOverride");
  }
  async function reset(tabId) {
    const entry = held.get(tabId);
    if (!entry?.emulating) return;
    entry.emulating = false;
    // Detaching alone drops the overrides; the explicit defaults cover a Chrome that keeps them.
    // #12983: bounded, so a page that never answers cannot keep the attachment, and with it the overrides.
    // A late answer sends none of the rest to a tab that has a new attachment or a new emulation by then.
    const wanted = () => held.get(tabId) === entry && !entry.emulating;
    let timer;
    await Promise.race([send(tabId, DEFAULTS, wanted).catch(() => {}),
      new Promise(done => { timer = setTimeout(done, RESET_WAIT); })]);
    clearTimeout(timer);
    // #14102: headers may use the attachment, or have begun to while the defaults were sent.
    if (held.get(tabId) !== entry || entry.headers || entry.emulating) return;
    held.delete(tabId);
    await chrome.debugger.detach({tabId}).catch(() => {});
  }
  // #14102: a service worker's own fetch belongs to no tab, so it would miss the headers. Chrome drops the bypass
  //   on Network.disable and ignores it without Network.enable.
  // Test: tests/extension/test_headers.mjs `the service-worker bypass survives a capture, an emulation and its reset`.
  async function bypass(tabId) {
    if (!held.get(tabId)?.headers) return;
    await chrome.debugger.sendCommand({tabId}, "Network.enable", {});
    if (!held.get(tabId)?.headers) return; // #12983: a late answer must not turn on what has ended meanwhile.
    await chrome.debugger.sendCommand({tabId}, "Network.setBypassServiceWorker", {bypass:true});
  }
  // Why: headers need an attachment for as long as their rules stand (#14102).
  // What: takes the tab's debugger turn, holds the attachment and turns the bypass on, each step bounded. Every
  //   refusal is a bare DebuggerBusy: `busy`'s cause carries Chrome's text.
  // Test: tests/extension/test_headers.mjs `a busy debugger answers DebuggerBusy and installs nothing`,
  //   `a page that never answers the bypass is DebuggerBusy inside 8 s`.
  async function holdForHeaders(tabId) {
    const busyNow = () => refuse("DebuggerBusy", {tab:tabId});
    listen();
    let turn, timer;
    try { turn = await claim(tabId); } catch { throw busyNow(); }
    const had = held.get(tabId)?.headers === true;
    if (turn.own) held.set(tabId, {grant:null, emulating:false, headers:true});
    else if (held.has(tabId)) held.get(tabId).headers = true;
    await turn.release(false);
    try {
      await Promise.race([bypass(tabId), new Promise((_, reject) => {
        timer = setTimeout(() => reject(busyNow()), BYPASS_WAIT);
      })]);
    } catch {
      if (!had) void releaseHeaders(tabId);
      throw busyNow();
    } finally { clearTimeout(timer); }
    if (!held.get(tabId)?.headers) throw busyNow(); // Chrome detached meanwhile.
  }
  // Ends the headers' use. A running act or capture may share the attachment, so the detach waits for its turn, and
  //   so does the bypass: a capture's reload needs it until Chrome showed its request (#14546). A use that begins
  //   meanwhile keeps both. The cleanup takes a turn of its own, so a command or new rules that come during it start
  //   after it, on a clean tab. END_WAIT bounds each of its two commands: together they end inside TURN_WAIT, and
  //   Chrome runs them before those of the next user, also when it answers late.
  // Test: tests/js/netcapture.test.mjs `header rules that end during a reload leave the bypass on until it is judged`,
  //   `what starts while header rules end keeps Network, its bypass and its debugger`.
  async function releaseHeaders(tabId) {
    const entry = held.get(tabId);
    if (!entry?.headers) return;
    entry.headers = false;
    while (turns.has(tabId)) await turns.get(tabId);
    const unused = () => held.get(tabId) === entry && !entry.headers;
    if (!unused()) return;
    const turn = await claim(tabId); // No await since the last check, so the turn is free and the attachment held.
    const end = async (method, params) => {
      let timer;
      await Promise.race([chrome.debugger.sendCommand({tabId}, method, params).catch(() => {}),
        new Promise(done => { timer = setTimeout(done, END_WAIT); })]);
      clearTimeout(timer);
    };
    try {
      await end("Network.setBypassServiceWorker", {bypass:false});
      if (!unused()) return;
      if (entry.emulating) await end("Network.disable", {});
      else {
        held.delete(tabId);
        await chrome.debugger.detach({tabId}).catch(() => {});
      }
    } finally { await turn.release(false); }
  }
  // #12244: what a refused attach can say about its holder, with Chrome's text minus any URL. `stuck` is our
  //   own leftover that would not detach; otherwise "already attached" is our running command.
  function busy(tabId, error, stuck) {
    const text = String(error?.message ?? error ?? "");
    const cause = text.replace(/[a-z][\w+.-]*:\/\/[^\s"']+/gi, "<url>").slice(0, 512);
    const named = (holder, next) => refuse("DebuggerBusy", {tab:tabId, holder, cause, next});
    if (ALREADY.test(text)) {
      return named("trusty-browser", stuck ? "a leftover Trusty Browser attachment would not detach; reload the " +
        "Trusty Browser extension, then retry" : ours);
    }
    if (/chrome-extension:\/\//i.test(text)) {
      // #12438: the remedy names the popup as well as the in-page menu.
      return named("extension-frame", "another extension, often a password manager, shows its own frame in this " +
        "page and Chrome lets no extension debug such a page; close that extension's in-page menu or popup, or " +
        "turn off its site access for this site, then retry");
    }
    return named("unknown", "Chrome refused the debugger for this page (see cause); reload the tab and retry");
  }
  // #12438: an attach Chrome has not answered within ATTACH_WAIT; no click was sent.
  // #12446: `hung` (never relayed) keeps this refusal from act()'s script-click fallback.
  function hung(tabId) {
    return Object.assign(refuse("DebuggerBusy", {tab:tabId, holder:"unknown",
      cause:`chrome.debugger.attach did not answer within ${ATTACH_WAIT} ms`,
      next:"Chrome did not answer the debugger for this page; another extension's in-page menu or popup, often a " +
        "password manager's, can hold it: close it, or turn off that extension's site access for this site, then " +
        "retry; if it persists, reload the tab"}), {hung:true});
  }
  // Attaches, or detaches our own leftover once (`clear`: no command of ours runs) and attaches again; every
  //   other refusal is `busy`'s named DebuggerBusy.
  async function attach(tabId, clear) {
    for (let tries = 0; ; tries++) {
      try {
        return await chrome.debugger.attach({tabId}, "1.3");
      } catch (error) {
        if (!clear || tries > 0 || !ALREADY.test(String(error?.message ?? error))) {
          throw busy(tabId, error, clear && tries > 0);
        }
        await chrome.debugger.detach({tabId}).catch(() => {});
      }
    }
  }
  // Why: one user of a tab's attachment at a time, and a leftover attachment of ours must not refuse every
  //   later click (#12244).
  // What: waits up to TURN_WAIT for the tab's earlier act, capture or apply to end (inside the broker's 8 s
  //   PAGE_WAIT with act's 5 s bound), then shares a held emulation attachment (`own` false) or attaches.
  //   "Already attached" after a clear turn is our own leftover: detach it and attach once more. Every other
  //   refusal is `busy`'s named DebuggerBusy. `release(detach)` ends the turn, detaching first when asked.
  //   #12438: an attach unanswered after ATTACH_WAIT ends the turn with `hung`'s DebuggerBusy, and an
  //   attachment that lands later is detached once the tab's turns end, unless emulation holds it.
  // Test: tests/extension/test_emulation.mjs `a leftover attachment of ours is detached and the click lands`,
  //   `two clicks on one tab take turns instead of refusing DebuggerBusy`,
  //   `a click behind a command still running is named and never detaches it`,
  //   `an extension frame in the page names its holder and a next step`,
  //   `an unknown attach refusal passes Chrome's text through without its URL`,
  //   `an attach that never answers is refused by name and frees the tab's turn`,
  //   `an attach that answers after the bound is detached, not leaked`,
  //   `a late attach behind a newer refused claim is detached once that turn ends`; real Chromium in
  //   tests/extension/test_debugger_uat.py.
  //   #12983: `over` resolves when a capture is stopped. While it waits for its turn, that ends its place at once with
  //   no attach; its place is empty then, but whoever comes behind it still waits for the users before it. An attach
  //   already sent and not answered is given up STOP_WAIT later as above.
  async function claim(tabId, over = null) {
    const before = turns.get(tabId);
    let end, timer;
    // A turn ends when this user and every earlier one have ended, so a later user that finds the tab
    //   attached after a clear wait knows no running command of ours holds it.
    const mine = new Promise(done => { end = done; }), queued = before ? Promise.all([before, mine]) : mine;
    turns.set(tabId, queued);
    const release = async detach => {
      if (detach) await chrome.debugger.detach({tabId}).catch(() => {});
      if (turns.get(tabId) === queued) turns.delete(tabId);
      end();
    };
    let stopped = false;
    void over?.then(() => { stopped = true; });
    const clear = !before || await Promise.race([before.then(() => true),
      new Promise(done => { timer = setTimeout(() => done(false), TURN_WAIT); }), ...(over ? [over] : [])]);
    clearTimeout(timer);
    if (stopped) {
      end();
      void queued.then(() => { if (turns.get(tabId) === queued) turns.delete(tabId); });
      throw refuse("DebuggerBusy", {tab:tabId});
    }
    if (held.has(tabId)) return {own:false, release};
    // #12438: a hung attach once kept the turn forever, so every later click read holder "trusty-browser".
    const attaching = attach(tabId, clear);
    let answered;
    try {
      answered = await Promise.race([attaching.then(() => true),
        new Promise(done => { timer = setTimeout(() => done(false), ATTACH_WAIT); }),
        ...(over ? [over.then(() => new Promise(done => setTimeout(() => done(false), STOP_WAIT)))] : [])]);
    } catch (error) {
      await release(false);
      throw error;
    } finally { clearTimeout(timer); }
    if (answered) return {own:true, release};
    // A late attachment is detached once every turn on the tab has ended, unless emulation now holds it: a
    //   user refused while its turn was registered would otherwise leave it attached.
    attaching.then(async () => {
      while (turns.has(tabId)) await turns.get(tabId);
      if (!held.has(tabId)) await chrome.debugger.detach({tabId}).catch(() => {});
    }, () => {});
    await release(false);
    throw hung(tabId);
  }
  async function apply(req) {
    const state = {javascript:req.javascript, color_scheme:req.color_scheme, width:req.width, height:req.height};
    if ((state.width === 0) !== (state.height === 0)) throw refuse("InvalidRequest");
    if (plain(state)) {
      await reset(req.tab);
      return state;
    }
    listen();
    // #12244: the attach takes the tab's turn, so it never races an act on the same tab.
    const {own, release} = await claim(req.tab);
    // #14102: marked before the turn ends, so headers that end now leave the attachment to this emulation.
    if (own) held.set(req.tab, {grant:req.grant, emulating:true, headers:false});
    else Object.assign(held.get(req.tab) ?? {}, {grant:req.grant, emulating:true});
    await release(false);
    try { await send(req.tab, state); } catch {
      await reset(req.tab);
      throw refuse("OutcomeUnknown");
    }
    return state;
  }
  return {
    spec, apply, reset,
    // #12983: `req` asks for the defaults, so it only removes state.
    resets:req => plain(req),
    held:tabId => held.has(tabId),
    bypass, holdForHeaders, releaseHeaders,
    headers:tabId => held.get(tabId)?.headers === true,
    // A command for an emulated tab under another grant resets it first: no state reaches the next holder.
    async guard(req) {
      if (Number.isInteger(req.tab) && held.get(req.tab)?.emulating && held.get(req.tab).grant !== req.grant) await reset(req.tab);
    },
    async resetGrant(grant) {
      await Promise.all([...held].filter(([, e]) => e.emulating && e.grant === grant).map(([tabId]) => reset(tabId)));
    },
    async resetAll() { await Promise.all([...held.keys()].map(reset)); },
    // A worker start holds no attachment of its own: detach any its previous run left.
    async sweep() {
      if (typeof chrome.debugger?.getTargets !== "function") return;
      const targets = await chrome.debugger.getTargets().catch(() => []);
      await Promise.all(targets.filter(t => t.attached && Number.isInteger(t.tabId))
        .map(t => chrome.debugger.detach({tabId:t.tabId}).catch(() => {})));
    },
    // act() and capture share a held attachment; `release(own)` detaches only one they attached (#12244).
    claim,
  };
})();
