// The action popup (#12436 refusal text, #12838 compact layout): setup.js runs in a vm against a minimal fake DOM.
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const source = await readFile(new URL("../../extension/setup.js", import.meta.url), "utf8");

function element() {
  const on = {};
  return {hidden:false, disabled:false, textContent:"", style:{setProperty(){}, removeProperty(){}}, on,
    querySelectorAll:() => [], addEventListener(type, fn){ on[type] = fn; }, replaceChildren(){}};
}

// `chrome` replaces the fake Chrome APIs; by default `load()` asks for status and the reply never comes, which
//   keeps the test on errorMessage alone.
function popup(chrome = {runtime:{sendMessage:() => new Promise(() => {})}, permissions:{}}) {
  const elements = new Map();
  const listeners = {addEventListener(){}};
  const ctx = vm.createContext({
    document:{getElementById:id => elements.get(id) ?? elements.set(id, element()).get(id),
      addEventListener(){}, documentElement:listeners},
    matchMedia:() => ({matches:false, addEventListener(){}}), addEventListener(){},
    chrome,
  });
  ctx.window = ctx;
  vm.runInContext(source, ctx);
  ctx.elements = elements;
  ctx.el = id => ctx.document.getElementById(id);
  return ctx;
}

const refusal = reason => Object.assign(new Error("Unauthorized"), {reason});

test("a parent-not-chrome refusal tells the owner to relaunch Chrome", () => {
  const text = popup().errorMessage(refusal("host_parent_not_chrome"));
  assert.match(text, /relaunch Chrome/);
  assert.match(text, /Google Chrome from \/Applications/);
  assert.match(text, /\(host_parent_not_chrome\)$/);
});

test("a pending Chrome update says relaunch, then the reason code", () => {
  assert.equal(popup().errorMessage(refusal("host_chrome_update_pending")),
    "Chrome has an update waiting. Relaunch Chrome, then Connect (host_chrome_update_pending)");
});

test("other refusal reasons keep the reason code text", () => {
  const ctx = popup();
  assert.equal(ctx.errorMessage(refusal("host_codesign")), "Unauthorized (host_codesign)");
  assert.equal(ctx.errorMessage(refusal("constructor")), "Unauthorized (constructor)");
  assert.equal(ctx.errorMessage(new Error("AuditUnavailable")), "AuditUnavailable");
});

// #12619: one Connect per profile reaches every page it can open, loopback http included.
const manifest = JSON.parse(await readFile(new URL("../../extension/manifest.json", import.meta.url), "utf8"));
const settle = async () => { for (let i = 0; i < 30; i++) await new Promise(r => setImmediate(r)); };
// Chrome's host permissions as the popup sees them: `request` grants manifest-declared optional patterns
//   only, and `contains` holds a pattern when it, or `<scheme>//*/*`, was granted.
function chromeReach(held, {connected:startConnected = false} = {}) {
  const perms = {held:new Set(held), requests:[]};
  const covered = pattern => perms.held.has(pattern) || perms.held.has(pattern.split("//")[0] + "//*/*");
  const connected = {value:startConnected};
  const sent = [];
  const chrome = {
    runtime:{getManifest:() => structuredClone(manifest), sendMessage:async message => {
      sent.push(message.type);
      if (message.type === "connect") connected.value = true;
      if (message.type === "revoke_grants") connected.value = false;
      return {ok:true, connected:connected.value, email:"qa@example.org"};
    }},
    permissions:{
      contains:async ({origins}) => origins.every(covered),
      request:async ({origins}) => {
        perms.requests.push(origins);
        if (origins.some(o => !manifest.optional_host_permissions.includes(o))) {
          throw new Error("Only permissions specified in the manifest may be requested.");
        }
        for (const o of origins) perms.held.add(o);
        return true;
      },
    },
  };
  // What pages.js `granted(origin)` asks Chrome before a page op on `origin`.
  const reaches = origin => { const u = new URL(origin); return covered(u.protocol + "//" + u.hostname + "/*"); };
  return {chrome, perms, reaches, connected, sent};
}
async function clickConnect(ctx) {
  await settle();
  ctx.elements.get("connect").on.click();
  await settle();
}

test("Connect in a profile that held only https reaches loopback http and no other http", async () => {
  const r = chromeReach(["https://*/*"]);
  const ctx = popup(r.chrome);
  await clickConnect(ctx);
  assert.equal(r.perms.requests.length, 1, "Connect asks Chrome once, inside the click");
  // #12838: the badge is the only "Connected"; the status line stays empty after a successful Connect.
  assert.deepEqual([r.connected.value, ctx.el("badge").textContent, ctx.el("status").textContent],
    [true, "Connected", ""]);
  for (const origin of ["http://127.0.0.1:7890", "http://localhost:47617", "https://a.test"]) {
    assert.equal(r.reaches(origin), true, origin);
  }
  assert.equal(r.reaches("http://example.test"), false);
});

test("a profile that already holds the whole reach connects without a prompt", async () => {
  const r = chromeReach(manifest.optional_host_permissions);
  await clickConnect(popup(r.chrome));
  assert.deepEqual([r.perms.requests, r.connected.value], [[], true]);
});

// #12838: a compact popup. Status and account sit at the top; exactly one of Connect and Disconnect shows;
//   the badge is the only connected indicator; the "Forget this profile" link and the mascot are gone.
const read = name => readFile(new URL("../../extension/" + name, import.meta.url), "utf8");
const [html, css] = await Promise.all([read("setup.html"), read("setup.css")]);
// Each action button and the section whose `hidden` shows or hides it (the HTML test pins the nesting).
const ACTIONS = {connect:"offline", disconnect:"online"};
const shownActions = ctx => Object.entries(ACTIONS)
  .filter(([button, section]) => !ctx.el(section).hidden && !ctx.el(button).hidden)
  .map(([button]) => button);
// Every element the popup wrote the word "Connected" into.
const saysConnected = ctx => [...ctx.elements].filter(([, el]) => el.textContent === "Connected").map(([id]) => id);

test("a connected popup shows the badge and account at the top, Disconnect alone, and no second Connected", async () => {
  const r = chromeReach(manifest.optional_host_permissions, {connected:true});
  const ctx = popup(r.chrome);
  await settle();
  assert.deepEqual(shownActions(ctx), ["disconnect"]);
  assert.equal(ctx.el("badge").hidden, false);
  assert.deepEqual(saysConnected(ctx), ["badge"]);
  assert.equal(ctx.el("connected-email").textContent, "qa@example.org");
  assert.equal(ctx.el("status").textContent, "");
});

test("Connect from a disconnected popup swaps to Disconnect alone, and only the badge says Connected", async () => {
  const r = chromeReach(manifest.optional_host_permissions);
  const ctx = popup(r.chrome);
  await settle();
  assert.deepEqual(shownActions(ctx), ["connect"]);
  assert.equal(ctx.el("badge").textContent, "Not connected");
  assert.equal(ctx.el("connect").disabled, false);
  await clickConnect(ctx);
  assert.deepEqual(shownActions(ctx), ["disconnect"]);
  assert.deepEqual(saysConnected(ctx), ["badge"]);
});

test("Disconnect sends revoke_grants and swaps to Connect alone with a Not connected badge", async () => {
  const r = chromeReach(manifest.optional_host_permissions, {connected:true});
  const ctx = popup(r.chrome);
  await settle();
  await ctx.el("disconnect").on.click();
  await settle();
  assert.equal(r.sent.at(-1), "revoke_grants");
  assert.deepEqual(shownActions(ctx), ["connect"]);
  assert.deepEqual([ctx.el("badge").textContent, ctx.el("status").textContent],
    ["Not connected", ""]);
  assert.deepEqual(saysConnected(ctx), []);
});

test("a refused Connect keeps Connect alone and shows the reason; a failed status read offers Retry", async () => {
  const refused = {runtime:{getManifest:() => structuredClone(manifest), sendMessage:async message =>
    message.type === "status" ? {ok:true, connected:false}
      : {ok:false, error:"Unauthorized", reason:"host_codesign"}},
  permissions:{contains:async () => true}};
  const ctx = popup(refused);
  await clickConnect(ctx);
  assert.deepEqual(shownActions(ctx), ["connect"]);
  assert.equal(ctx.el("status").textContent, "Unauthorized (host_codesign)");

  let up = false;
  const down = {runtime:{getManifest:() => structuredClone(manifest), sendMessage:async () =>
    up ? {ok:true, connected:false} : {ok:false, error:"AuditUnavailable"}}, permissions:{contains:async () => true}};
  const ctx2 = popup(down);
  await settle();
  assert.deepEqual([shownActions(ctx2), ctx2.el("retry").hidden, ctx2.el("badge").hidden],
    [[], false, true]);
  assert.equal(ctx2.el("status").textContent, "AuditUnavailable");
  up = true;
  ctx2.el("retry").on.click();
  await settle();
  assert.deepEqual([shownActions(ctx2), ctx2.el("retry").hidden, ctx2.el("status").textContent],
    [["connect"], true, ""]);
});

test("the page puts the badge and account above the buttons and carries no Forget or mascot", async () => {
  const at = id => { const i = html.indexOf(`id="${id}"`); assert.notEqual(i, -1, id); return i; };
  for (const button of ["connect", "disconnect"]) assert.ok(at("badge") < at(button), `badge above ${button}`);
  // The account shows in the connected state only, first in its section.
  assert.ok(at("online") < at("connected-email") && at("connected-email") < at("disconnect"), "account on top");
  // Each button sits inside the section `ACTIONS` names, so one `hidden` flag decides which shows.
  for (const [button, section] of Object.entries(ACTIONS)) {
    const open = at(section);
    assert.ok(open < at(button) && at(button) < html.indexOf("</section>", open), `${button} in #${section}`);
  }
  assert.equal(html.match(/>\s*Connected\s*</g), null, "no static Connected text besides the badge");
  for (const [name, text] of [["setup.html", html], ["setup.css", css], ["setup.js", source]]) {
    assert.doesNotMatch(text, /forget|robot|#stage|id="stage"/i, name);
  }
  assert.match(html, /<output id="status" aria-live="polite">/);
  // `button { display: block }` outranks the browser's own `[hidden]` rule; without this one Retry always shows.
  assert.match(css, /\[hidden\] \{ display: none !important; \}/);
});
