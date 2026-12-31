// #11213: page_console_read with reload=true in real Chromium, beside the cases of test_console_read.mjs.
// Why: only Chromium shows in which order it reports that a page was replaced, and what else it reports in the same
//   way: a page written anew, a child frame that moves, an address changed without a load.
// What: a loopback server lists its requests, and each case has a browser of its own. lib/reload_case.mjs acts at chosen
//   commands of the read, and names the step and the events when a case fails.
// Run: node --test crates/trusty-browser/tests/extension/test_console_reload.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {OPEN} from "./lib/chromium.mjs";
import {CANCELS, FROM_WORKER, LEAVES, OVERTAKEN, WHILE_ARMED, read, staged} from "./lib/reload_case.mjs";

const SLOW = 3000; // ms the server takes for a reload of /slow; the read waits 5 s.
// Logs the number of this load of the tab before anything else.
const COUNTS = `<!doctype html><script>sessionStorage.n = 1 + Number(sessionStorage.n ?? 0); console.log("load " + sessionStorage.n);</script>`;
const PAGES = {
  "/form":`<!doctype html><p>Form</p><form id="f" method="post" action="/done"><input name="item" value="1"></form>`,
  "/done":`<!doctype html><p>Done</p>`,
  "/parent":`${COUNTS}<p>Parent</p><iframe src="/child"></iframe>`,
  "/child":`<!doctype html><p>Child</p>`,
  "/child-2":`<!doctype html><p>Child 2</p>`,
  "/next":`<!doctype html><p>Next</p>`,
  "/landed":`<!doctype html><script>console.log("landed");</script><p>Landed</p>`,
  // Writes itself anew as soon as a reload has loaded it.
  "/rewrites":`${COUNTS}<p>Rewrites</p><script>addEventListener("load", () => setTimeout(() => {
    if (sessionStorage.n === "1") return;
    document.open(); document.write("<p>written</p>"); document.close();
  }, 0), {once:true});</script>`,
};
// A service worker that takes the open page at once and answers /from-worker alone.
const WORKER = `addEventListener("install", () => skipWaiting());
addEventListener("activate", e => e.waitUntil(clients.claim()));
addEventListener("fetch", e => { if (new URL(e.request.url).pathname === "/from-worker") e.respondWith(new Response("worker")); });`;
// The server, what it received as "METHOD /path", and `hold`: called for /next, which is answered when it resolves.
function site() {
  const requests = [], one = {requests, hold:async () => {}, count:line => requests.filter(r => r === line).length};
  one.serve = (req, res) => {
    const {pathname} = new URL(req.url, "http://127.0.0.1");
    requests.push(`${req.method} ${pathname}`);
    req.resume();
    const again = one.count(`${req.method} ${pathname}`) > 1;
    const send = () => { res.writeHead(200, {"Content-Type":"text/html; charset=utf-8"}); res.end(PAGES[pathname] ?? `${COUNTS}<p>${pathname}</p>`); };
    if (pathname === "/sw.js") {
      res.writeHead(200, {"Content-Type":"text/javascript"});
      res.end(WORKER);
    } else if (pathname === "/from-worker") res.end("server");
    else if (pathname === "/away" && again) { // Another origin of the same server.
      res.writeHead(302, {Location:`http://localhost:${req.socket.localPort}/landed`});
      res.end();
    } else if (pathname === "/slow" && again) setTimeout(send, SLOW);
    else if (pathname === "/next") one.hold().then(send, send);
    else send();
  };
  return one;
}

const why = seen => `${seen.fault ?? "no fault"}; reply ${JSON.stringify(seen.reply).slice(0, 160)}; last seen: ${seen.trace.slice(-8).join(", ")}`;
function show(t, name, seen) {
  t.diagnostic(`${name}: ${JSON.stringify(seen)}`);
  assert.equal(seen.fault, null, `${name}: ${why(seen)}`);
  assert.equal(seen.attached, false, `${name}: the debugger stayed attached; ${why(seen)}`);
}
// The read answered with the new document alone, from its first inline script on. `log`: that script's message.
function fresh(t, name, seen, log) {
  show(t, name, seen);
  assert.equal(seen.reply.ok, true, `${name}: ${why(seen)}`);
  const {result} = seen.reply;
  assert.deepEqual([result.reloaded, result.stopped, result.document], [true, "window", seen.after], `${name}: ${why(seen)}`);
  assert.notEqual(seen.after, seen.before, `${name}: the document stayed; ${why(seen)}`);
  assert.deepEqual(result.console.map(e => [e.text, e.before_call]), [[log, false]], `${name}: ${why(seen)}`);
  assert.equal(seen.sent.filter(m => m === "Page.reload").length, 1, `${name}: ${why(seen)}`);
}

test("a page written anew with document.open does not end the read, before, during or after the reload", {timeout:120000}, t => {
  const one = site();
  return staged(t, one, async ({step, url}) => {
    const {tab} = await step("open the page", OPEN, url + "page");
    const text = await step("write the page anew before the read", `async tab => (await chrome.scripting.executeScript({target:{tabId:tab},
      world:"MAIN", func:() => { document.open(); document.write("<p>written</p>"); document.close(); return document.body.innerText; }}))[0].result`, tab);
    assert.equal(text, "written", "the page was not written anew, so the case proves nothing");
    fresh(t, "written before", await step("read, written before", read(), {tab}), "load 2");
    const act = {does:"open", seen:"Page.documentOpened"};
    fresh(t, "written while armed", await step("read, written while the check is set up", read(WHILE_ARMED), {tab, act}), "load 3");
    const other = await step("open the page that writes itself", OPEN, url + "rewrites");
    const seen = await step("read, written after the reload", read(), {tab:other.tab, window_ms:1500});
    fresh(t, "written after", seen, "load 2");
    assert.ok(seen.trace.some(line => line.includes("Page.documentOpened")), `the page never wrote itself; ${why(seen)}`);
  });
});

test("a child frame that moves or goes, and an address changed without a load, do not end the read", {timeout:120000}, t => {
  const one = site();
  return staged(t, one, async ({step, url}) => {
    for (const [does, seen, path] of [["child leaves", "Page.frameNavigated child /child-2", "/parent"],
      ["child removed", "Page.frameDetached", "/parent"], ["push", "Page.navigatedWithinDocument /pushed", "/pushed"],
      ["hash", "Page.navigatedWithinDocument /parent", "/parent"]]) {
      const {tab} = await step(`open the page for "${does}"`, OPEN, url + "parent");
      const got = await step(`read, "${does}" while the check is set up`, read(WHILE_ARMED), {tab, act:{does, seen}});
      fresh(t, does, got, "load 2");
      assert.equal(got.path, path, `${does}: ${why(got)}`);
    }
  });
});

test("20 reloads in a row, and one of a slow server, each show the new document from its first inline script on", {timeout:120000}, t => {
  const one = site();
  return staged(t, one, async ({step, url}) => {
    const {tab} = await step("open the page", OPEN, url + "page"), orders = {};
    for (let n = 2; n <= 21; n++) {
      const seen = await step(`reload ${n - 1} of 20`, read(), {tab});
      fresh(t, `reload ${n - 1}`, seen, `load ${n}`);
      assert.equal(one.count("GET /page"), n, `the page was not loaded once; ${why(seen)}`);
      const order = seen.trace.map(line => line.replace(/^\d+ /, "")).filter(line => /^(Page\.frame|Runtime|Fetch)/.test(line)).join(", ");
      orders[order] = (orders[order] ?? 0) + 1;
    }
    t.diagnostic(`MEASURED, no verdict: the events of a reload, in order, with their number: ${JSON.stringify(orders)}`);
    const slow = await step("open the slow page", OPEN, url + "slow");
    fresh(t, "slow server", await step("read, slow server", read(), {tab:slow.tab}), "load 2");
  });
});

// lib/reload_case.mjs LEAVES says how the order is made certain. Chrome may name the new document before it says that the
//   old contexts are gone, or not say the latter; the first of the two then is that name, and the diagnostic shows it.
test("a page that leaves while the reload's check is set up is not reloaded", {timeout:120000}, t => {
  const one = site();
  return staged(t, one, async ({step, run, url}) => {
    // Tells the worker that /next was asked for, and holds the answer until Chrome confirmed the check.
    one.hold = () => run(`async () => {
      globalThis.__arrived = true;
      for (const end = Date.now() + 5000; !globalThis.__armed && Date.now() < end;) await new Promise(done => setTimeout(done, 10));
    }`);
    for (const leaves of ["before", "after"]) for (const at of ["first", "named"]) {
      const name = `leaves ${leaves} Fetch.enable, heard at the ${at} event`, from = one.count("GET /next");
      const {tab} = await step(`open the page: ${name}`, OPEN, url + "page");
      await step(`reset: ${name}`, "() => { globalThis.__arrived = globalThis.__armed = false; }");
      const seen = await step(`read: ${name}`, read(LEAVES), {tab, act:{leaves, at}});
      show(t, name, seen);
      const heard = seen.trace.findIndex(line => line.includes("the read hears Fetch.enable at"));
      const named = seen.trace.findIndex(line => line.includes("Page.frameNavigated top /next"));
      t.diagnostic(`MEASURED, no verdict: ${name}: ${seen.trace[heard]}; the new document was named ${named > heard ? "after" : "before"} that`);
      assert.equal(seen.reply.error, "DocumentChanged", `${name}: ${why(seen)}`);
      assert.ok(!seen.sent.includes("Page.reload"), `${name}: a page the lease does not name was reloaded; ${why(seen)}`);
      assert.deepEqual([seen.path, seen.after === seen.before, one.count("GET /next") - from], ["/next", false, 1], `${name}: ${why(seen)}`);
    }
  });
});

test("a page that leaves as the reload goes out is not answered for, though Chrome reloads the next one", {timeout:120000}, t => {
  const one = site();
  return staged(t, one, async ({step, url}) => {
    const {tab} = await step("open the page", OPEN, url + "page");
    const seen = await step("read, with a leave as the reload goes out", read(OVERTAKEN), {tab, window_ms:1500});
    show(t, "leaves as the reload goes out", seen);
    // Chrome loaded /next twice: by the leave and by the reload. Otherwise the case proves nothing.
    assert.deepEqual([seen.path, one.count("GET /next"), one.count("GET /page")], ["/next", 2, 1], why(seen));
    assert.equal(seen.sent.filter(m => m === "Page.reload").length, 1, why(seen));
    assert.deepEqual([seen.reply.ok, seen.reply.error, seen.reply.document], [false, "DocumentChanged", seen.after], why(seen));
    assert.ok(!("result" in seen.reply), why(seen));
  });
});

test("Cancel right after the reload went out never sends a submitted form again, and the page stays", {timeout:240000}, async t => {
  for (const busy of [false, true]) {
    const name = busy ? "Cancel, page busy at the detach" : "Cancel", one = site();
    await staged(t, one, async ({step, url}) => {
      const {tab} = await step("open the form", OPEN, url + "form");
      await step("send the form and wait for its result", `async tab => {
        const trace = globalThis.__trace = [];
        await chrome.scripting.executeScript({target:{tabId:tab}, func:() => { setTimeout(() => document.getElementById("f").requestSubmit(), 0); }});
        for (const end = Date.now() + 10000; Date.now() < end; await new Promise(done => setTimeout(done, 100))) {
          const [at] = await chrome.scripting.executeScript({target:{tabId:tab}, func:() => location.pathname + " " + document.readyState}).catch(() => [{}]);
          if (at.result !== trace.at(-1)) trace.push(at.result);
          if (at.result === "/done complete") return;
        }
        throw new Error("the form's result never loaded");
      }`, tab);
      assert.equal(one.count("POST /done"), 1, "the form was not sent once before the read");
      const ask = `async tab => (await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", func:${FROM_WORKER}}))[0].result`;
      if (busy) {
        await step("the page gets a service worker", `async tab => {
          await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", func:async () => {
            const taken = new Promise(done => navigator.serviceWorker.addEventListener("controllerchange", done, {once:true}));
            await navigator.serviceWorker.register("/sw.js");
            await taken;
          }});
        }`, tab);
        assert.equal(await step("ask the service worker before the read", ask, tab), "worker");
      }
      const seen = await step(`read, ${name}`, read(CANCELS), {tab, act:{busy}});
      show(t, name, seen);
      assert.deepEqual([seen.reply.error, seen.reply.reason], ["OutcomeUnknown", "user_cancelled"], why(seen));
      assert.equal(seen.sent.filter(m => m === "Page.reload").length, 1, why(seen));
      // A request the page makes now reaches the server after one that a late reload would have made.
      await step("the page answers and its tab is idle", `async tab => {
        await chrome.scripting.executeScript({target:{tabId:tab}, func:async () => { await fetch("/later"); }});
        for (const end = Date.now() + 5000; (await chrome.tabs.get(tab)).status !== "complete"; await new Promise(done => setTimeout(done, 50))) {
          if (Date.now() > end) throw new Error("the tab is still loading");
        }
      }`, tab);
      if (busy) {
        // Chrome did not answer the restore of the bypass before the detach, and the tab still has its service worker back.
        assert.ok(seen.trace.some(line => line.endsWith("cut off by the detach: Network.setBypassServiceWorker")), why(seen));
        assert.ok(seen.trace.some(line => line.endsWith("/from-worker during the check: server")), why(seen));
        assert.equal(await step("ask the service worker after the read", ask, tab), "worker", why(seen));
      }
      assert.equal(one.count("GET /later"), 1, `the page's request did not arrive: ${one.requests}`);
      assert.equal(one.count("POST /done"), 1, `the form was sent again; ${why(seen)}`);
      assert.deepEqual([seen.after, seen.path], [seen.before, "/done"], why(seen));
    });
  }
});

test("a reload that ends on another origin shows the new document, or says DocumentChanged when it may not be read", {timeout:240000}, async t => {
  for (const [name, hosts] of [["readable", ["http://127.0.0.1/*", "http://localhost/*"]], ["not readable", ["http://127.0.0.1/*"]]]) {
    const one = site();
    await staged(t, {...one, hosts}, async ({step, url}) => {
      const {tab} = await step(`open the page, other origin ${name}`, OPEN, url + "away");
      const seen = await step(`read, other origin ${name}`, read(), {tab});
      assert.deepEqual([one.count("GET /away"), one.count("GET /landed")], [2, 1], `${name}: ${one.requests}; ${why(seen)}`);
      if (hosts.length === 2) {
        fresh(t, name, seen, "landed");
        assert.equal(seen.path, "/landed", why(seen));
        return;
      }
      show(t, name, seen);
      assert.deepEqual([seen.reply.ok, seen.reply.error, seen.after], [false, "DocumentChanged", null], `${name}: ${why(seen)}`);
      assert.ok(!JSON.stringify(seen.reply).includes("landed"), why(seen));
    });
  }
});
