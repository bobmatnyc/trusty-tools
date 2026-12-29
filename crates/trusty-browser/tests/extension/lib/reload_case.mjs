// #11213: what the real-Chromium cases of test_console_reload.mjs share.
// Why: a case that stops must say where. A test that only runs into its time limit names neither its step nor what
//   Chrome had sent by then.
// What: `staged` runs a case in a Chromium of its own; each `step` has a name and a bound, and a failure names the
//   step, the last commands and events of the tab, and what the server received. `read` makes the worker's script for one
//   read with reload.
import {setTimeout as rest} from "node:timers/promises";
import {withChromium} from "./chromium.mjs";

const CASE = 100000; // ms; the tests' own limit is above it, so that this one ends the case and names the step.

// `body({step, url})`: `step(name, script, arg, ms)` runs `script(arg)` in the worker. At a limit the browser is ended as
//   at a test's limit, so withChromium still removes it and its files. `requests` is the server's list.
export async function staged(t, {serve, requests = [], ...options}, body) {
  const end = new AbortController();
  let now = "start Chromium", over = false;
  const limit = setTimeout(() => { over = true; end.abort(); }, CASE);
  t.signal.addEventListener("abort", () => end.abort(), {once:true});
  try {
    return await withChromium({name:t.name, signal:end.signal}, null, async ({run, url}) => {
      const step = async (name, script, arg, ms = 30000) => {
        now = name;
        const timer = new AbortController();
        try {
          return await Promise.race([run(script, arg),
            rest(ms, null, {signal:timer.signal}).then(() => { throw new Error(`no answer within ${ms} ms`); })]);
        } catch (error) {
          const trace = await Promise.race([run("() => globalThis.__trace ?? []").catch(e => [e.message]),
            rest(3000, ["the worker does not answer"], {ref:false})]);
          t.diagnostic(`trace: ${JSON.stringify(trace)}`);
          throw new Error(`${error.message}; last seen: ${trace.slice(-6).join(", ")}; server: ${requests.slice(-4).join(", ")}`);
        } finally { timer.abort(); }
      };
      return body({step, run, url});
    }, {serve, ...options});
  } catch (error) {
    t.diagnostic(`server: ${requests.join(", ")}`);
    throw new Error(`step "${now}": ${over ? `the case took more than ${CASE} ms: ` : ""}${error.message}`);
  } finally { clearTimeout(limit); }
}

// One read with reload of `tab`. `hook({method, send, ...})` stands in for a debugger command and answers for it; it can
//   act between the command and its answer. The read gives its check 5 s in all, so a hook's waits are short.
// Answers {before, after}: the document at each end, null when the page did not answer; the reply; whether the debugger
//   was still attached 2 s after it; the commands sent; the trace; and `fault`, what went wrong in the hook, or in a
//   command unless the hook marked its error `expected`. The read itself gets every error.
export const read = (hook = "null") => `async ({tab, window_ms = 300, act = null}) => {
  const api = chrome.debugger, real = api.sendCommand, began = performance.now(), sent = [];
  const trace = globalThis.__trace = [], rest = ms => new Promise(done => setTimeout(done, ms));
  const note = text => { if (trace.length < 400) trace.push(Math.round(performance.now() - began) + " " + text); };
  let fault = null;
  const until = async (what, check, ms = 1500) => {
    note("wait for " + what);
    for (const end = performance.now() + ms; performance.now() < end; await rest(20)) {
      const got = await check();
      if (got) return got;
    }
    throw new Error("never came: " + what);
  };
  const inPage = async func => (await chrome.scripting.executeScript({target:{tabId:tab, frameIds:[0]}, world:"MAIN",
    injectImmediately:true, func}))[0];
  const look = () => Promise.race([inPage(() => location.pathname).catch(() => null), rest(3000).then(() => null)]);
  const path = url => { try { return new URL(url).pathname; } catch { return String(url); } };
  const about = {"Page.frameStartedNavigating":p => p.navigationType + " " + path(p.url),
    "Page.frameNavigated":p => (p.frame.parentId ? "child " : "top ") + path(p.frame.url),
    "Page.navigatedWithinDocument":p => path(p.url), "Page.frameDetached":p => p.reason, "Page.documentOpened":p => path(p.frame?.url),
    "Page.javascriptDialogOpening":p => p.type, "Runtime.executionContextsCleared":() => "",
    "Fetch.requestPaused":p => p.request.method + " " + path(p.request.url)};
  const onEvent = (source, method, p = {}) => {
    if (source.tabId === tab && Object.hasOwn(about, method)) note((source.sessionId ? "in a child: " : "") + method + " " + about[method](p));
  };
  const hook = ${hook};
  api.sendCommand = async function (target, method, ...more) {
    sent.push(method);
    note("> " + method);
    const send = () => real.call(api, target, method, ...more);
    if (!hook) return send();
    try { return await hook({method, params:more[0], send, act, tab, trace, note, until, inPage}); } catch (error) {
      if (!error.expected) fault ??= method + ": " + error.message;
      throw error;
    }
  };
  api.onEvent.addListener(onEvent);
  try {
    const before = await look();
    if (!before) throw new Error("the page does not answer before the read");
    const ask = {id:"r", email:"qa@example.org", grant:"g", tab, op:"page_console_read", document:before.documentId,
      window_ms, max_entries:200, reload:true};
    const reply = await __qa.command(ask).catch(error => __qa.failure(ask, error));
    note("reply " + (reply.error ?? "ok"));
    const holds = async () => (await api.getTargets()).some(t => t.tabId === tab && t.attached);
    let attached = await holds();
    for (const end = performance.now() + 2000; attached && performance.now() < end; attached = await holds()) await rest(25);
    const after = await look();
    return {before:before.documentId, after:after?.documentId ?? null, path:after?.result ?? null, reply, attached, sent, trace, fault};
  } finally {
    api.sendCommand = real;
    api.onEvent.removeListener(onEvent);
  }
}`;

// While the reload's check is set up (after Fetch.enable was answered, before the read hears it), the page does `act`
//   and the hook waits until `act.seen` is in the trace.
export const WHILE_ARMED = `async ({method, send, act, trace, until, tab}) => {
  const answer = await send();
  if (method !== "Fetch.enable") return answer;
  const from = trace.length;
  await chrome.scripting.executeScript({target:{tabId:tab, frameIds:[0]}, world:"MAIN", args:[act.does],
    func:does => { setTimeout(() => ({
      "open":() => { document.open(); document.write("<p>written</p>"); document.close(); },
      "child leaves":() => { document.querySelector("iframe").src = "/child-2"; },
      "child removed":() => document.querySelector("iframe").remove(),
      "push":() => history.pushState(null, "", "/pushed"),
      "hash":() => { location.hash = "part"; },
    })[does](), 0); }});
  await until(act.does, () => trace.slice(from).some(line => line.includes(act.seen)));
  return answer;
}`;

// The page leaves for /next while the check is set up. The server keeps its answer until `__armed`, so the leave can only
//   end after Chrome answered Fetch.enable; the read hears that answer at the event `act.at` of the leave. It then decides
//   in that same turn of the worker, before Chrome's next event, so `first` is the moment between the two events.
export const LEAVES = `async ({method, send, act, note, until, inPage, tab}) => {
  if (method !== "Fetch.enable") return send();
  const leave = () => inPage(() => { setTimeout(() => { location.href = "/next"; }, 0); });
  if (act.leaves === "before") { await leave(); await until("GET /next at the server", () => globalThis.__arrived); }
  // Added after the read's own listener, which must hear each event first, as without a hook.
  let gone;
  const left = new Promise(done => { gone = done; }), onEvent = (source, name, p = {}) => {
    if (source.tabId !== tab || source.sessionId) return;
    const named = name === "Page.frameNavigated" && !p.frame.parentId;
    if (named || (act.at === "first" && name === "Runtime.executionContextsCleared")) { gone(name); }
  };
  chrome.debugger.onEvent.addListener(onEvent);
  try {
    const answer = await send();
    if (act.leaves === "after") { await leave(); await until("GET /next at the server", () => globalThis.__arrived); }
    globalThis.__armed = true;
    const at = await Promise.race([left, new Promise(done => setTimeout(done, 1500, null))]);
    if (!at) throw new Error("never came: the end of the leave");
    note("the read hears Fetch.enable at " + at);
    return answer;
  } finally { chrome.debugger.onEvent.removeListener(onEvent); }
}`;

// The page leaves for /next as the read sends Page.reload. The command reaches Chrome only once Chrome has named /next, so
//   the order is certain, and /next is what Chrome reloads. The gate's last command is answered once that is shown too, so
//   the read could take it for its own document.
export const OVERTAKEN = `async ({method, send, trace, note, until, inPage}) => {
  const shown = () => trace.filter(line => line.includes("Page.frameNavigated top /next")).length;
  if (method === "Page.reload") {
    await inPage(() => { setTimeout(() => { location.href = "/next"; }, 0); });
    await until("the end of the leave", () => shown() === 1, 3000);
    note("Page.reload reaches Chrome");
    return send();
  }
  const answer = await send();
  if (method === "Network.setBypassServiceWorker" && shown()) await until("the reload of /next", () => shown() === 2, 900);
  return answer;
}`;

// The page asks for /from-worker, which its service worker answers with "worker", and the server otherwise.
export const FROM_WORKER = `async () => (await (await fetch("/from-worker")).text()).slice(0, 6)`;

// The user presses Cancel in the step in which Page.reload goes out.
// Why: 800 ms after a Cancel the read waits for no answer any more. It sends the commands that undo its work and
//   detaches; Chrome runs them or drops their effect with the attachment, and rejects each one it has not answered yet.
// What: such a rejection is `expected`: this message alone, after the Cancel alone, and only for the four that the page's process answers.
//   `act.busy` makes sure of that order: the page is busy from before the detach until after it, so its process
//   answers nothing. The page asks its service worker before that, while the read keeps the worker out.
export const CANCELS = `(() => {
  const UNDOES = ["Network.setBypassServiceWorker", "Runtime.disable", "Network.disable", "Page.disable"];
  let cancelled = false;
  return async ({method, params, send, act, note, tab, inPage}) => {
    if (cancelled) {
      try { return await send(); } catch (error) {
        error.expected = error.message === "Detached while handling command." && UNDOES.includes(method) && !params?.bypass;
        if (error.expected) note("cut off by the detach: " + method);
        throw error;
      }
    }
    if (method !== "Page.reload") return send();
    if (act?.busy) {
      note("/from-worker during the check: " + (await inPage(${FROM_WORKER})).result);
      await inPage(() => { setTimeout(() => { for (const end = performance.now() + 2000; performance.now() < end;); }, 100); });
    }
    const answer = send();
    TrustyCancel.cancel(tab, {x:-1000, y:-1000});
    cancelled = true;
    note("Cancel");
    return answer;
  };
})()`;
