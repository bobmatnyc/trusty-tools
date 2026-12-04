// The action popup's refusal text (#12436): setup.js runs in a vm against a minimal fake DOM.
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
function chromeReach(held) {
  const perms = {held:new Set(held), requests:[]};
  const covered = pattern => perms.held.has(pattern) || perms.held.has(pattern.split("//")[0] + "//*/*");
  const connected = {value:false};
  const chrome = {
    runtime:{getManifest:() => structuredClone(manifest), sendMessage:async message => {
      if (message.type === "connect") connected.value = true;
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
  return {chrome, perms, reaches, connected};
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
  assert.deepEqual([r.connected.value, ctx.elements.get("status").textContent], [true, "Connected"]);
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
