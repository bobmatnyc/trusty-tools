// #14102: a value page_headers sets never leaves its exact origin, in real Chromium with the shipped extension.
// Why: a site list checks only the origin of the call. What the page then does (a redirect, a frame, a subresource)
//   is held by the two session rules alone, and the fake Chrome of test_headers.mjs only shows their text.
// What: the target is one loopback port. The other places are another port of the same host and `localhost`, both
//   with host access, so nothing but the rules keeps a header from them. Loads and fetches are redirected there, and
//   the target's page puts an image, a script and a frame there. Every request logs the header it received.
//   Then the same steps run with the rules' URL filter widened, where the value must arrive elsewhere: the check
//   can fail. The names are invented.
// Run: node --test crates/trusty-browser/tests/extension/test_headers_sites_live.mjs
// Test: `a redirect, a frame or a subresource takes the value to no other origin`.
import assert from "node:assert/strict";
import {createServer} from "node:http";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {OPEN, sleep, withChromium} from "./lib/chromium.mjs";

const FIXTURE = fileURLToPath(new URL("fixtures/streamed_fallback.html", import.meta.url));
const NAME = "x-preview-invented", VALUE = "invented value 14102";
const ASK = `async req => {
  const ask = {id:1, email:"qa@example.org", grant:"g", ...req};
  try { return await __qa.command(ask); } catch (error) { return __qa.failure(ask, error); }
}`;
const GO = "async ({tab, url}) => { await chrome.tabs.update(tab, {url}); }";
// What the target's page asks for: `urls` is {fetch, image, script, frame}, each a list.
const PAGE = `async ({tab, urls}) => {
  await chrome.scripting.executeScript({target:{tabId:tab}, world:"MAIN", args:[urls], func:async urls => {
    for (const url of urls.fetch) await fetch(url, {cache:"no-store"}).catch(() => {});
    for (const [tag, list] of [["img", urls.image], ["script", urls.script], ["iframe", urls.frame]]) {
      for (const url of list) await new Promise(done => {
        const node = document.createElement(tag);
        node.onload = node.onerror = done;
        node.src = url;
        document.body.append(node);
      });
    }
  }});
}`;
// With `__wide` set, a rule loses its origin: the control run.
const PRELUDE = `{
  chrome.identity.getProfileUserInfo = async () => ({email:"qa@example.org"});
  const dnr = chrome.declarativeNetRequest, update = dnr.updateSessionRules.bind(dnr);
  dnr.updateSessionRules = change => {
    if (globalThis.__wide) for (const rule of change.addRules ?? []) rule.condition.regexFilter = "^http";
    return update(change);
  };
}`;

test("a redirect, a frame or a subresource takes the value to no other origin", {timeout:120000}, async t => {
  let log = [];
  const serve = (req, res) => {
    const url = new URL(req.url, "http://" + req.headers.host);
    log.push({origin:url.origin, path:url.pathname, got:req.headers[NAME] ?? "none"});
    const to = url.searchParams.get("to");
    res.writeHead(to ? 302 : 200, {"Cache-Control":"no-store", "Access-Control-Allow-Origin":"*",
      "Content-Type":url.pathname.endsWith("script") ? "text/javascript" : "text/html", ...(to ? {Location:to} : {})});
    res.end(to || url.pathname.endsWith("script") ? "" : "<title>page</title><body>ready</body>");
  };
  const servers = [createServer(serve), createServer(serve)];
  for (const server of servers) await new Promise(done => server.listen(0, "127.0.0.1", done));
  const [target, port] = servers.map(s => `http://127.0.0.1:${s.address().port}`);
  const others = [port, port.replace("127.0.0.1", "localhost")];
  const seen = async (origin, path) => {
    for (let i = 0; i < 100; i++) {
      const hit = log.find(r => r.origin === origin && r.path === path);
      if (hit) return hit.got;
      await sleep(100);
    }
    return assert.fail(`${origin}${path} was never asked for`);
  };
  try {
    await withChromium(t, FIXTURE, async ({run}) => {
      const {tab} = await run(OPEN, target + "/start");
      // Runs every step under a new set; answers what each of the other origins received.
      const steps = async () => {
        const set = await run(ASK, {op:"page_headers", tab, origin:target, headers:[{name:NAME, value:VALUE}]});
        assert.deepEqual(set.result, {active:1}, JSON.stringify(set));
        log = [];
        const got = {};
        const other = async (origin, path) => { got[origin + path] = await seen(origin, path); };
        for (const [i, origin] of others.entries()) {
          await run(GO, {tab, url:`${target}/hop${i}?to=${origin}/load`});
          assert.equal(await seen(target, `/hop${i}`), VALUE, "the first hop is the target");
          await other(origin, "/load");
        }
        await run(GO, {tab, url:target + "/page"});
        assert.equal(await seen(target, "/page"), VALUE);
        await sleep(500);
        const at = path => others.map(origin => origin + path);
        await run(PAGE, {tab, urls:{image:at("/image"), script:at("/script"), frame:at("/frame"),
          fetch:[target + "/data", ...at("/fetch"), ...others.map((o, i) => `${target}/ask${i}?to=${o}/fetched`)]}});
        for (const path of ["/data", "/ask0", "/ask1"]) assert.equal(await seen(target, path), VALUE, path);
        for (const path of ["/fetch", "/fetched", "/image", "/script", "/frame"]) {
          for (const origin of others) await other(origin, path);
        }
        // Also a request no step names, such as an icon's.
        for (const r of log) if (r.origin !== target && r.got !== "none") got[r.origin + r.path] = r.got;
        return got;
      };
      const got = await steps();
      assert.equal(Object.keys(got).length, 12, JSON.stringify(got));
      assert.deepEqual(Object.entries(got).filter(([, value]) => value !== "none"), [], "the value left its origin");
      await run("() => { globalThis.__wide = true; }");
      const wide = await steps();
      for (const path of ["/load", "/fetch", "/fetched", "/image", "/script", "/frame"]) {
        assert.equal(wide[port + path], VALUE, `the check cannot fail for ${path}`);
      }
    }, {prelude:PRELUDE, hosts:["http://127.0.0.1/*", "http://localhost/*"]});
  } finally { for (const server of servers) server.close(); }
});
