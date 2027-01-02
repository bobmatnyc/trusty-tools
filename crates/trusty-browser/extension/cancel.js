// The user's Cancel on one tab (#12983): what it stops, and the state it leaves the tab in.
// Why: the user must be able to stop the agent in one tab at once, without losing the browser connection, and the
//   agent must then ask the user before it goes on there.
// What: `start` registers a tab command under way; pages.js races it against `over` and gives `hook` what stops
//   the work itself. `cancel` blocks the tab, ends its commands with OutcomeUnknown, reason user_cancelled, and
//   removes its extra request headers, its emulation and its marks. While the tab is blocked, `admit` refuses its
//   commands with UserCancelled. The state ends by `selected` (see SELECT_ENDS_CANCEL), `closed` and `reset` (the
//   native link is gone). No other tab, grant or connection is touched. Top-level code touches no `chrome` API.
// Test: tests/js/cancel.test.mjs; the headers: tests/extension/test_cancel_headers.mjs.
globalThis.TrustyCancel = (() => {
  // #12983: THE rule that ends a cancelled tab. true: the first browser_select after a Cancel is refused, so its agent
  //   hears of the Cancel whatever became of the lease, and a later one ends the state. false: every browser_select is
  //   refused until the user releases the tab, for which no control exists yet. Closing the tab or a lost link ends the
  //   state either way. `next` follows the rule.
  // Test: `the rule that ends a cancelled tab is one switch and its text follows it`.
  const SELECT_ENDS_CANCEL = true;
  const NEXT = "The user cancelled work on this tab, which also ends its extra request headers and its emulation. " +
    (SELECT_ENDS_CANCEL ? "Ask the user before you call browser_select for it again; " +
      "the first browser_select after a Cancel is refused with this text, a later one is not"
      : "Only the user can release the tab: ask the user; browser_select does not end this");
  // How long the next browser_select waits for what a Cancel still has to undo; the broker waits 8 s for it.
  const SETTLE_MS = 3000;
  // A click this close to the agent's own input, or this soon after it, is the agent's.
  const AIM_PX = 2, AIM_MS = 1000;
  // cancelled: tab -> whether a browser_select has been refused since the last Cancel.
  const cancelled = new Map(), running = new Map(), dues = new Map(), aims = new Map();
  const refuse = (error, fields) => Object.assign(new Error(error), {fields});
  const refusal = tab => refuse("UserCancelled", {tab, next:NEXT});
  const stoppedError = () => refuse("OutcomeUnknown", {reason:"user_cancelled", site:"cancel", next:NEXT});

  // Work a Cancel started on `tab`; `settled` waits for all of it.
  function owe(tab, work) {
    const due = Promise.allSettled([dues.get(tab), work]).then(() => { if (dues.get(tab) === due) dues.delete(tab); });
    dues.set(tab, due);
  }
  const attempt = async fn => fn();
  async function settled(tab) {
    if (!dues.has(tab)) return;
    let timer;
    await Promise.race([dues.get(tab), new Promise(done => { timer = setTimeout(done, SETTLE_MS); })]);
    clearTimeout(timer);
  }

  // One command on `tab`. `over` rejects at a Cancel; `check` throws after one; `hook(fn)` runs `fn` at the Cancel,
  //   or at once when it already happened.
  function start(tab) {
    let reject;
    const over = new Promise((_, no) => { reject = no; });
    over.catch(() => {});
    const hooks = [];
    const run = {stopped:false, over,
      check() { if (run.stopped) throw stoppedError(); },
      hook(fn) { if (run.stopped) owe(tab, attempt(fn)); else hooks.push(fn); },
      stop() {
        run.stopped = true;
        reject(stoppedError());
        for (const fn of hooks) owe(tab, attempt(fn));
      },
      end() {
        const runs = running.get(tab);
        runs?.delete(run);
        if (runs?.size === 0) running.delete(tab);
      }};
    if (!running.has(tab)) running.set(tab, new Set());
    running.get(tab).add(run);
    return run;
  }

  // Why: a trusted click of the agent looks like the user's; it must never press Cancel, also when the banner did
  //   not move out of its way (indicator_content.js `point`).
  // What: the agent's input goes to `at` until `done`. A Cancel click there is dropped and sets `hit`, so the
  //   agent's click is not reported as one the page got.
  // Test: `the agent's own trusted click on the button cancels nothing and is not reported as done`.
  function aim(tab, at) {
    const mine = {x:at.x, y:at.y, until:Infinity, hit:false, done() { mine.until = Date.now() + AIM_MS; }};
    aims.set(tab, mine);
    return mine;
  }
  function own(tab, at) {
    const mine = aims.get(tab);
    if (!mine) return false;
    if (Date.now() > mine.until) { aims.delete(tab); return false; }
    if (!(Math.abs(at?.x - mine.x) <= AIM_PX && Math.abs(at?.y - mine.y) <= AIM_PX)) return false;
    mine.hit = true;
    return true;
  }

  // The user pressed Cancel in `tab`, at `at` (viewport CSS pixels). The commands' answers leave at once.
  function cancel(tab, at) {
    if (own(tab, at)) return false;
    cancelled.set(tab, false);
    // The commands first: each ends its debugger turn, which the header removal waits for.
    for (const run of [...(running.get(tab) ?? [])]) run.stop();
    // #13580: a running capture, and what a finished one still holds for the broker.
    attempt(() => globalThis.TrustyNetCapture?.cancelTab(tab)).catch(() => {});
    attempt(() => globalThis.TrustyConsoleRead?.cancelTab(tab)).catch(() => {}); // #11213
    globalThis.TrustyPageDom?.cancelTab(tab); // #14814: the DOM it holds for the next page.
    // #14102: a removal Chrome does not confirm keeps the tab refused by headers.js `free`, so nothing waits here.
    attempt(() => globalThis.TrustyHeaders?.cancelled(tab)).catch(() => {});
    owe(tab, attempt(() => globalThis.TrustyEmulation?.reset(tab)));
    attempt(() => globalThis.TrustyControlIndicator?.cancelled?.(tab)).catch(() => {});
    return true;
  }

  // Why: the broker must still be able to undo state on a cancelled tab: it sends a header clear and an emulation
  //   reset itself, and a refusal would end the connection or keep the tab from every later browser_select. The first
  //   browser_select is refused because an idle Cancel is otherwise told to nobody: with an expired lease the next op
  //   ends in the broker as StaleLease, and the select that follows would end the state unseen.
  // What: throws unless `req` may run. Those two run, and `noted` puts `user_cancelled`, the next step, in their
  //   result, so a broker that knows the field still refuses the agent's own call. An older broker answers an agent's
  //   clear as done and its emulation reset as BrowserRefused. A capture's fetch belongs to the stopped capture, so
  //   it is OutcomeUnknown too.
  // Test: `after a Cancel every op on the tab is refused and the user is named`,
  //   `the broker's own reset and clear still run on a cancelled tab`,
  //   `the first browser_select after each Cancel is refused and the next one ends the state`.
  function admit(req) {
    if (!cancelled.has(req.tab)) return;
    if (req.op === "page_tab" && SELECT_ENDS_CANCEL && cancelled.get(req.tab)) return;
    if (req.op === "page_headers" && req.origin === null) return;
    if (req.op === "page_emulate" && globalThis.TrustyEmulation.resets(req)) return;
    if (req.op === "page_tab") cancelled.set(req.tab, true);
    throw req.op === "page_capture_fetch" ? stoppedError() : refusal(req.tab);
  }
  const noted = (tab, result) => cancelled.has(tab) ? {...result, user_cancelled:NEXT} : result;
  return {start, admit, noted, refusal, cancel, aim, settled,
    blocked:tab => cancelled.has(tab),
    // Whether a command is under way in `tab`, whatever its grant or link.
    busy:tab => running.has(tab),
    // page_tab, which the broker sends only for browser_select, is about to run; a Cancel during it stays.
    selected(tab, run) { if (SELECT_ENDS_CANCEL && !run.stopped) cancelled.delete(tab); },
    closed(tab) { cancelled.delete(tab); aims.delete(tab); globalThis.TrustyPageDom?.cancelTab(tab); },
    reset() { cancelled.clear(); aims.clear(); globalThis.TrustyPageDom?.cancelAll(); }};
})();
