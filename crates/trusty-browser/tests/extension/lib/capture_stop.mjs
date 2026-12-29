// #12983: how the real-Chromium test of a stopped capture measures, apart from the browser, so that
// tests/js/capture_stop_measure.test.mjs can check it on the fake Chrome. Used by test_capture_stop_live.mjs and, with
// `read`, for the console read in test_console_read.mjs (#11213).
export const LIMIT = 2000; // The promise, and emulation.js TURN_WAIT.
export const STALL = 250;  // ms the worker's own timers may be late in all before a miss says nothing.
export const TRIES = 5;

// Why: a slow machine must not fail the promise, and a slow machine must not excuse a miss either.
// What: `ok` for a turn that came inside LIMIT while Chrome was silent; a stalled worker can only have made it later.
//   `failed` for a miss of a worker that ran on time. `void` when nothing was measured: the page answered after all,
//   or the turn was missed while the worker itself stood still.
export function judge({ms, error, silent, late}) {
  if (!silent) return "void";
  if (!error && ms < LIMIT) return "ok";
  return late > STALL ? "void" : "failed";
}
// Measures with `take(n)` until one sample counts. Void samples alone never pass.
export async function measured(take, note = () => {}) {
  const all = [];
  for (let n = 1; n <= TRIES; n++) {
    const sample = await take(n), verdict = judge(sample);
    all.push(sample);
    note(`${verdict}: turn after ${Math.round(sample.ms)} ms, worker late by ${Math.round(sample.late)} ms`);
    if (verdict === "ok") return sample;
    if (verdict === "failed") throw new Error(`the turn was not free within ${LIMIT} ms: ${JSON.stringify(sample)}`);
  }
  throw new Error(`no measurement counts: ${JSON.stringify(all)}`);
}

// In the worker: starts a capture (`read`: a console read) on `tab`, makes the page silent, stops the capture and takes the turn at once.
// `at`: the command before which the page's script stops answering, null for a capture that records. `busy`: how long
//   that script runs, in ms. `withhold`: a command never handed to Chrome, whose wait the stop then falls into; the
//   page is not made busy then. `stop`: cancel, grant or link.
// Answers {ms, error, silent, late, sent, reply}: the time from the stop to the turn, with the attach of the next command;
//   whether a command of the capture was still unanswered then; how late the worker's own 25 ms timer was in all; the
//   commands sent since the stop, and `all` of the capture; how the capture ended.
export const MEASURE = `async ({tab, stop, at, busy, withhold, reload, read = false}) => {
  const api = chrome.debugger, real = api.sendCommand, log = [], rest = ms => new Promise(done => setTimeout(done, ms));
  const spin = async () => {
    await chrome.scripting.executeScript({target:{tabId:tab}, args:[busy],
      func:function pageSpin(ms) { setTimeout(() => { for (const end = Date.now() + ms; Date.now() < end;); }, 0); }});
    await rest(200);
  };
  let quiet = false;
  api.sendCommand = async function (target, method, ...more) {
    if (method === at) { await spin(); quiet = true; }
    const one = {method, quiet, ok:false};
    log.push(one);
    if (method === withhold) return new Promise(() => {});
    const answer = await real.call(this, target, method, ...more);
    one.ok = true;
    return answer;
  };
  try {
    const [{documentId}] = await chrome.scripting.executeScript({target:{tabId:tab}, func:function pageHere() { return 1; }});
    const base = {email:"qa@example.org", grant:"g", tab}, ask = read ? {...base, id:"c", op:"page_console_read",
      document:documentId, window_ms:30000, max_entries:100, reload:reload === true} : {...base, id:"c", op:"page_capture_network",
      document:documentId, window_ms:60000, until:"window", include_bodies:false, url_filter:null, max_body_bytes:1000, reload};
    const work = __qa.command(ask).catch(error => __qa.failure(ask, error));
    const until = withhold ?? at ?? (read ? "Runtime.enable" : "Target.setAutoAttach");
    for (let i = 0; i < 400 && !log.some(one => one.method === until); i++) await rest(25);
    if (!log.some(one => one.method === until)) throw new Error("the capture never sent " + until + ": " + JSON.stringify(log));
    await rest(200);
    if (!at && !withhold) { await spin(); quiet = true; }
    if (withhold) quiet = true;
    const from = log.length, began = performance.now();
    let late = 0, last = began, ticking = true;
    void (async () => {
      while (ticking) { await rest(25); const now = performance.now(); late += Math.max(0, now - last - 30); last = now; }
    })();
    if (stop === "cancel") TrustyCancel.cancel(tab, {x:-1000, y:-1000});
    else if (stop === "grant") void __qa.command({id:"x", op:"grant_end", email:"qa@example.org", grant:"g", reason:"revoked", last:true});
    else reconnect();
    let turn = null, error = null;
    try { turn = await TrustyEmulation.claim(tab); } catch (failed) { error = failed.message; }
    const now = performance.now(), ms = now - began, sent = log.slice(from).map(one => one.method);
    late += Math.max(0, now - last - 30);
    ticking = false;
    const silent = log.some(one => (one.quiet || one.method === withhold) && !one.ok);
    await turn?.release(turn.own);
    return {ms, error, silent, late, sent, all:log.map(one => one.method), reply:await work};
  } finally { api.sendCommand = real; }
}`;

// What a sample's commands must show: nothing prepared after the stop, and the load stopped before requests may go on.
export function orderly({sent, all}, reload) {
  const prepared = sent.filter(m => /^(Page\.(enable|reload|getFrameTree)|Fetch\.enable)$/.test(m));
  const halt = all.indexOf("Page.stopLoading"), unhold = all.indexOf("Fetch.disable");
  return prepared.length === 0 && (!reload || (halt >= 0 && unhold > halt));
}
