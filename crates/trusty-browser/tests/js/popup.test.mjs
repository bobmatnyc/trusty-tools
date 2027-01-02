// The action popup (#12436 refusal text, #12838 compact layout): setup.js runs in a vm against a minimal fake DOM.
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

import {codeFixture, connectGrant} from "./fixture.mjs";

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

// #14980: a missing service is repaired by the README's own commands.
test("an unreachable service names the install command of the README", async () => {
  const readme = await readFile(new URL("../../README.md", import.meta.url), "utf8");
  const block = readme.split("\n## Install\n")[1].split("```sh\n")[1].split("```")[0];
  const command = block.trim().split("\n").join(" && ");
  assert.match(command, /trusty-browser setup$/);
  for (const cause of ["Specified native messaging host not found.", "Enrollment disconnected", "BrowserDisconnected"]) {
    const text = popup().errorMessage(new Error(cause));
    assert.match(text, /could not reach its local service/);
    assert.ok(text.endsWith(": " + command), text);
  }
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

// #12982: the popup names the extension build the profile runs, from the running manifest's version_name, and,
//   while connected, whether it is the build the Trusty Browser service expects (the handshake's asset stamp).
const LOADED = "9.9.9+deadbeefdeadbeef";
const CURRENT = /is the build the Trusty Browser service expects/;
const MISMATCH = /service expects build/;
// #14662: the text for a worker that runs other code than the files the popup came from.
const OLDER = "Chrome still runs the older Trusty Browser extension code."
  + " Reload Trusty Browser at chrome://extensions, then click Connect.";
const CODE_ID = source.match(/^const CODE_ID = "([0-9a-f]{16})";$/m)?.[1];
// A popup whose manifest carries `versionName` (omitted when undefined) and whose worker answers `status`; the
//   worker runs the popup's own code unless `status` says otherwise.
async function buildPopup(versionName, status) {
  const shown = {...structuredClone(manifest), version:"9.9.9"};
  if (versionName !== undefined) shown.version_name = versionName;
  const ctx = popup({runtime:{getManifest:() => structuredClone(shown), sendMessage:async () => ({ok:true, code:CODE_ID, ...status})},
    permissions:{contains:async () => true}});
  await settle();
  return ctx;
}
const buildText = ctx => ctx.el("build").hidden ? "" : ctx.el("build").textContent;

test("the popup shows the loaded version_name from the running manifest, connected or not", async () => {
  for (const connected of [null, "g-000000000001"]) {
    const ctx = await buildPopup(LOADED, {connected, email:"qa@example.org"});
    assert.equal(ctx.el("version").textContent, "Extension " + LOADED, String(connected));
    assert.equal(ctx.el("version").hidden, false);
    // The version line is not the error line.
    assert.equal(ctx.el("status").textContent, "");
  }
});

test("a connected popup whose loaded build is the expected one says it is current", async () => {
  const ctx = await buildPopup(LOADED, {connected:"g-1", email:"qa@example.org", expected_assets:"deadbeefdeadbeef"});
  assert.match(buildText(ctx), CURRENT);
  assert.doesNotMatch(buildText(ctx), MISMATCH);
});

test("a connected popup whose loaded build differs names the loaded and the expected build", async () => {
  const ctx = await buildPopup(LOADED, {connected:"g-1", email:"qa@example.org", expected_assets:"0123456789abcdef"});
  const text = buildText(ctx);
  assert.match(text, /this profile runs build deadbeefdeadbeef/);
  assert.match(text, /service expects build 0123456789abcdef/);
  assert.doesNotMatch(text, CURRENT);
});

test("an unknown expected or loaded build makes no claim of current or of a mismatch", async () => {
  const cases = {
    "not connected": [LOADED, {connected:null, expected_assets:"deadbeefdeadbeef"}],
    "an answer without the field": [LOADED, {connected:"g-1"}],
    "an acknowledgement without assets": [LOADED, {connected:"g-1", expected_assets:null}],
    "a version_name without a stamp": ["9.9.9", {connected:"g-1", expected_assets:"deadbeefdeadbeef"}],
    "no version_name": [undefined, {connected:"g-1", expected_assets:"deadbeefdeadbeef"}],
    "an expected value of the wrong shape": [LOADED, {connected:"g-1", expected_assets:"DEADBEEFDEADBEEF"}],
    "markup as the expected value": [LOADED, {connected:"g-1", expected_assets:"<b>deadbeef</b>"}],
    "an empty loaded stamp equals nothing": ["9.9.9+", {connected:"g-1", expected_assets:""}],
  };
  for (const [name, [versionName, status]] of Object.entries(cases)) {
    const ctx = await buildPopup(versionName, {email:"qa@example.org", ...status});
    assert.equal(buildText(ctx), "", name);
  }
});

test("without a version_name the popup shows the manifest version and nothing about the build", async () => {
  const ctx = await buildPopup(undefined, {connected:"g-1", email:"qa@example.org", expected_assets:"deadbeefdeadbeef"});
  assert.equal(ctx.el("version").textContent, "Extension 9.9.9");
  assert.equal(buildText(ctx), "");
});

test("a failed status read still shows the loaded version and no build claim", async () => {
  const ctx = popup({runtime:{getManifest:() => ({...structuredClone(manifest), version_name:LOADED}),
    sendMessage:async () => ({ok:false, error:"AuditUnavailable", code:CODE_ID})}, permissions:{contains:async () => true}});
  await settle();
  assert.equal(ctx.el("version").textContent, "Extension " + LOADED);
  assert.equal(buildText(ctx), "");
});

// #14662: Chrome closed during an upgrade shows the new manifest at its next start and runs the old worker code.
// The `status` answers of the real 0.13.1 worker (extension 0.2.3): worker.js, codes.js and tests/js/fixture.mjs of
//   tag trusty-browser-v0.13.1, with the stamp of the live upgrade run in the manifest and the acknowledgement.
const UPGRADED = "0.2.4+f3262872a616acc0";
const ANSWERS_0_13_1 = {
  connected:{ok:true, email:"qa@example.org", profile:"example", connected:"g-000000000001", expected_assets:"f3262872a616acc0"},
  "not connected":{ok:true, email:"qa@example.org", profile:"example", connected:null, expected_assets:"f3262872a616acc0"},
  "not paired":{ok:true, email:"qa@example.org", profile:null, connected:null, expected_assets:null},
  "broker away":{ok:false, error:"Enrollment disconnected"},
};
const answering = (versionName, answer) => popup({runtime:{
  getManifest:() => ({...structuredClone(manifest), version_name:versionName}), sendMessage:answer},
permissions:{contains:async () => true}});

test("the real 0.13.1 worker's answers make the popup say that Chrome runs the older code", async () => {
  for (const [name, answer] of Object.entries(ANSWERS_0_13_1)) {
    const ctx = answering(UPGRADED, async () => structuredClone(answer));
    await settle();
    assert.equal(buildText(ctx), OLDER, name);
    assert.equal(ctx.el("version").textContent, "Extension " + UPGRADED, name);
  }
});

test("a worker of any other build is older code, and the Out of date text keeps its place", async () => {
  for (const code of ["0123456789abcdef", null, "", 7]) {
    const ctx = await buildPopup(LOADED, {connected:"g-1", expected_assets:"deadbeefdeadbeef", code});
    assert.equal(buildText(ctx), OLDER, String(code));
  }
  const stale = await buildPopup(LOADED, {connected:"g-1", expected_assets:"0123456789abcdef", code:undefined});
  assert.match(buildText(stale), MISMATCH);
});

test("the older-code text stays after Disconnect and after a refused Connect", async () => {
  const ctx = answering(UPGRADED, async ({type}) => type === "connect" ? {ok:false, error:"Unauthorized"}
    : type === "status" ? structuredClone(ANSWERS_0_13_1.connected) : {ok:true, revoked:1});
  await settle();
  await ctx.el("disconnect").on.click();
  assert.deepEqual([ctx.el("badge").textContent, buildText(ctx)], ["Not connected", OLDER]);
  await clickConnect(ctx);
  assert.deepEqual([ctx.el("status").textContent, buildText(ctx)], ["Unauthorized", OLDER]);
});

test("the current worker never reads as older code, whatever its link and the broker do", async () => {
  const STAMP = "f3262872a616acc0", OTHER = "0123456789abcdef";
  // The popup on the worker that worker.js of this tree runs; the build text it shows.
  const seen = async (f, versionName = UPGRADED) => {
    const ctx = answering(versionName, f.popup);
    // The fake worker's answer needs several rounds; an unanswered popup would prove nothing.
    for (let i = 0; i < 10 && !ctx.el("version").textContent; i++) await settle();
    assert.equal(ctx.el("version").textContent, "Extension " + versionName);
    return [buildText(ctx), ctx];
  };
  const starting = await codeFixture({stamp:STAMP, ack:false});
  assert.equal((await seen(starting))[0], "", "no handshake yet");
  await starting.handshake(undefined, {assets:STAMP});
  assert.equal((await seen(starting))[0], "", "not connected");
  await connectGrant(starting);
  assert.match((await seen(starting))[0], CURRENT, "connected");
  assert.equal((await seen(starting, "0.2.4"))[0], "", "a manifest without a stamp");
  const [, open] = await seen(starting);
  await open.el("disconnect").on.click();
  assert.deepEqual([open.el("badge").textContent, buildText(open)], ["Not connected", ""], "after Disconnect");
  assert.equal((await seen(await codeFixture({stamp:STAMP, local:{}})))[0], "", "not paired");
  const away = await codeFixture({stamp:STAMP});
  away.setBroker(() => "disconnect");
  assert.equal((await seen(away))[0], "", "broker away");
  const other = await codeFixture({stamp:STAMP, ack:false});
  await other.handshake(undefined, {assets:OTHER});
  await connectGrant(other);
  assert.match((await seen(other))[0], MISMATCH, "a broker of another version");
  const silent = answering(UPGRADED, () => new Promise(() => {}));
  await settle();
  assert.equal(buildText(silent), "", "no answer yet");
  const none = answering(UPGRADED, async () => undefined);
  await settle();
  assert.equal(buildText(none), "", "no reply");
});

// #14662 with #14980: the status line says what stops the connection, so a missing service never hides behind older
//   code; the build line names a mismatch before older code, and older code before the expected build.
test("a missing service, a build mismatch and older code each keep their place when several apply", async () => {
  const AWAY = /^Trusty Browser could not reach its local service\. .*&& trusty-browser setup$/, NONE = /^$/;
  const OLDER_ONLY = new RegExp("^" + OLDER.replaceAll(".", "\.") + "$");
  const away = {ok:false, error:"Enrollment disconnected"};
  const linked = expected_assets => ({ok:true, connected:"g-1", email:"qa@example.org", expected_assets});
  const same = linked("deadbeefdeadbeef"), other = linked("0123456789abcdef");
  for (const [name, answer, status, build] of [
    ["older code, no service", away, AWAY, OLDER_ONLY],
    ["current code, no service", {...away, code:CODE_ID}, AWAY, NONE],
    ["older code, another build expected", other, NONE, /^Out of date: .*Reload the extension/],
    ["older code, this build expected", same, NONE, OLDER_ONLY],
    ["current code, another build expected", {...other, code:CODE_ID}, NONE,
      /^Out of date: .*Reload the extension .* then click Connect\.$/],
    ["current code, this build expected", {...same, code:CODE_ID}, NONE, CURRENT],
  ]) {
    const ctx = answering(LOADED, async () => structuredClone(answer));
    await settle();
    assert.match(ctx.el("status").textContent, status, name);
    assert.match(buildText(ctx), build, name);
  }
});

// #15003: one table for the popup and for `trusty-browser check`, whose half tests/link_check.rs reads.
test("the popup says what the table that check shares with it says", async () => {
  const text = await readFile(new URL("../fixtures/check_and_popup.tsv", import.meta.url), "utf8");
  const rows = text.split("\n").filter(l => l && !l.startsWith("#")).map(l => l.split("\t"));
  assert.equal(rows.length, 40);
  const [NEW, OLD] = ["deadbeefdeadbeef", "fedcba9876543210"];
  const code = {own:CODE_ID, older:"0123456789abcdef", none:undefined, malformed:"x".repeat(5000), unanswered:undefined};
  const says = {expected:CURRENT, older:/^Chrome still runs the older .* Reload .* then click Connect\.$/,
    outdated:/^Out of date: .* Reload the extension at chrome:\/\/extensions, then click Connect\.$/};
  // The first step a text asks for, read from the text.
  const stepIn = text => /trusty-browser setup/.test(text) ? "setup" : /reload/i.test(text) ? "reload" : "none";
  const afterSetup = ([runs, shown]) => rows.find(r => r[0] === runs && r[1] === shown && r[2] === "current");
  for (const row of rows) {
    const [runs, shown, broker, popup, check, , first, differs] = row, name = row.join(" ");
    const ctx = await buildPopup("9.9.9+" + (shown === "new" ? NEW : OLD), {connected:"g-1", email:"qa@example.org",
      expected_assets:NEW, code:code[runs]});
    const line = buildText(ctx), step = stepIn(line);
    // The state: both call it current, or neither does; an old broker lets `check` say only that it is not known.
    assert.ok(Object.hasOwn(says, popup), name);
    for (const [kind, words] of Object.entries(says)) assert.equal(words.test(line), kind === popup, `${name}: ${line}`);
    if (check !== "unknown") assert.equal(check === "current", popup === "expected", name);
    // The step: the same one, or `setup` for the broker first and then the popup's.
    assert.equal(step === first, differs === "-", `${name}: the popup asks for ${step}`);
    if (differs !== "-") assert.deepEqual([first, broker === "current"], ["setup", false], name);
    assert.equal(afterSetup(row)[6], step, `${name}: once setup has run, check asks for the popup's step`);
  }
  assert.equal(rows.filter(r => r[7] === "setup_then_reload").length, 27);
  assert.equal(rows.filter(r => r[7] === "broker_only").length, 3);
});

test("the version lines are plain text after the controls, wrap inside the popup, and are not #status", () => {
  // Manifest and daemon values reach the page through textContent only.
  assert.doesNotMatch(source, /innerHTML|outerHTML|insertAdjacentHTML|document\.write/);
  const at = id => html.indexOf(`id="${id}"`);
  assert.ok(at("retry") < at("version") && at("version") < at("build"), "version lines follow the controls");
  assert.match(html, /<p id="version"><\/p>/);
  assert.match(html, /<p id="build" hidden><\/p>/);
  assert.doesNotMatch(html.slice(at("version") - 80, at("build") + 40), /aria-hidden/);
  assert.match(css, /\.about p \{[^}]*overflow-wrap: anywhere;/);
});

// #11529 GAP: the worker's `pairing_error` (a handshake that timed out or closed with no refusal) reaches the status
//   line as text; without one the line stays empty.
test("a pairing that failed without a refusal is shown in the status line", async () => {
  const text = "Pairing timed out: the broker did not answer. After an upgrade, reload the extension at chrome://extensions.";
  for (const connected of [null, "g-1"]) {
    const ctx = await buildPopup(LOADED, {connected, email:"qa@example.org", pairing_error:text});
    assert.equal(ctx.el("status").textContent, text, String(connected));
  }
  for (const pairing_error of [null, "", undefined, 7]) {
    const ctx = await buildPopup(LOADED, {connected:null, email:"qa@example.org", pairing_error});
    assert.equal(ctx.el("status").textContent, "", String(pairing_error));
  }
});

// #11529 with #14980: with no service there is no status to read, so the install command is the line; once the
//   service answers again, a pairing that still fails is.
test("an unreachable service outranks a pairing failure, which shows once the service answers", async () => {
  const pairing_error = "Pairing failed: the broker closed the connection before acknowledging.";
  for (const cause of ["Specified native messaging host not found.", "Enrollment disconnected"]) {
    let up = false;
    const ctx = popup({runtime:{getManifest:() => structuredClone(manifest), sendMessage:async () =>
      up ? {ok:true, connected:null, email:"qa@example.org", pairing_error} : {ok:false, error:cause, pairing_error}},
    permissions:{contains:async () => true}});
    await settle();
    assert.match(ctx.el("status").textContent,
      /^Trusty Browser could not reach its local service\. .*trusty-browser setup$/, cause);
    assert.equal(ctx.el("retry").hidden, false);
    up = true;
    ctx.el("retry").on.click();
    await settle();
    assert.equal(ctx.el("status").textContent, pairing_error, cause);
  }
});

// #11529: Connect while pairing keeps failing waits for an acknowledgement that never comes, and the worker answers
//   `BrowserDisconnected`; the service still answers `status`, so the pairing failure is the line, not the
//   unreachable-service text. A service that does not answer `status` keeps that text.
test("Connect while pairing keeps failing shows the pairing failure, not an unreachable service", async () => {
  const pairing_error = "Pairing failed: the broker closed the connection before acknowledging.";
  for (const statusUp of [true, false]) {
    const ctx = popup({runtime:{getManifest:() => structuredClone(manifest), sendMessage:async message =>
      message.type === "connect" ? {ok:false, error:"BrowserDisconnected"}
      : statusUp ? {ok:true, connected:null, email:"qa@example.org", pairing_error}
      : {ok:false, error:"Specified native messaging host not found."}},
    permissions:{contains:async () => true, request:async () => true}});
    await settle();
    ctx.el("connect").on.click();
    await settle();
    const text = ctx.el("status").textContent;
    if (statusUp) assert.equal(text, pairing_error);
    else assert.match(text, /^Trusty Browser could not reach its local service\. /);
    assert.equal(ctx.el("connect").disabled, false, String(statusUp));
  }
});

// #11529 with #14662 and #15003: the status line holds one text, a missing service before a pairing failure; the
//   build line keeps its own order beside it. Each text that asks for a step beside a pairing failure asks for a reload.
test("a pairing failure, a missing service, a build mismatch and older code keep their places together", async () => {
  const pairing_error = "Pairing timed out: the broker did not answer. After an upgrade, reload the extension at chrome://extensions.";
  const AWAY = /^Trusty Browser could not reach its local service\. .*&& trusty-browser setup$/, NONE = /^$/;
  const PAIRING = /^Pairing timed out: .* reload the extension/, OUTDATED = /^Out of date: .*Reload the extension/;
  const OLD = /^Chrome still runs the older .* Reload Trusty Browser/;
  const [same, other, older] = ["deadbeefdeadbeef", "0123456789abcdef", "0123456789abcdef"];
  const away = {ok:false, error:"Enrollment disconnected"}, up = {ok:true, connected:"g-1", email:"qa@example.org"};
  for (const [name, answer, status, build, afterConnect] of [
    ["no service, older code, another build", {...away, code:older, expected_assets:other}, AWAY, OLD, OLD],
    ["no service, current code, another build", {...away, code:CODE_ID, expected_assets:other}, AWAY, NONE, NONE],
    ["older code, another build", {...up, code:older, expected_assets:other}, PAIRING, OUTDATED, OLD],
    ["older code, this build", {...up, code:older, expected_assets:same}, PAIRING, OLD, OLD],
    ["older code, build unknown", {...up, code:older, expected_assets:null}, PAIRING, OLD, OLD],
    ["current code, another build", {...up, code:CODE_ID, expected_assets:other}, PAIRING, OUTDATED, NONE],
    ["current code, this build", {...up, code:CODE_ID, expected_assets:same}, PAIRING, CURRENT, NONE],
    ["current code, build unknown", {...up, code:CODE_ID, expected_assets:null}, PAIRING, NONE, NONE],
    ["older code, not connected", {...up, connected:null, code:older, expected_assets:other}, PAIRING, OLD, OLD],
  ]) {
    const ctx = popup({runtime:{getManifest:() => ({...structuredClone(manifest), version_name:LOADED}),
      sendMessage:async ({type}) => type === "connect" ? {ok:false, error:"BrowserDisconnected"}
        : structuredClone({...answer, pairing_error})},
    permissions:{contains:async () => true, request:async () => true}});
    await settle();
    assert.match(ctx.el("status").textContent, status, name);
    assert.match(buildText(ctx), build, name);
    // A Connect that waits in vain keeps the order; with no grant left the popup claims no build.
    await clickConnect(ctx);
    assert.match(ctx.el("status").textContent, status, name + ", after Connect");
    assert.match(buildText(ctx), afterConnect, name + ", after Connect");
  }
});

// #14996: with the broker stopped the native host exits without a reply. ASSUMPTION: that Chrome then reports one of
//   these two texts is read from Chromium's source, not recorded from a real Chrome. They are kNativeHostExited and
//   kHostInputOutputError in extensions/browser/api/messaging/native_message_host.cc (a write that meets the exited
//   host gives the second); native_message_process_host.cc closes the port with them.
const BROKER_STOPPED = ["Native host has exited.", "Error when communicating with the native messaging host."];
test("a stopped broker names the install command of the README, paired or not", async () => {
  const readme = await readFile(new URL("../../README.md", import.meta.url), "utf8");
  const command = readme.split("\n## Install\n")[1].split("```sh\n")[1].split("```")[0].trim().split("\n").join(" && ");
  assert.equal(command, "cargo install trusty-browser --locked && trusty-browser setup");
  const repair = "Trusty Browser could not reach its local service. To install or repair it, run in Terminal: " + command;
  for (const message of BROKER_STOPPED) for (const paired of [true, false]) {
    const name = message + (paired ? " paired" : " not paired");
    // The real worker: its one-shot native port closes with Chrome's text before any reply.
    const f = await codeFixture(paired ? {} : {local:{}});
    f.setBroker(() => "disconnect");
    f.chrome.runtime.lastError = {message};
    const ctx = popup({runtime:{getManifest:() => structuredClone(manifest), sendMessage:f.popup},
      permissions:{contains:async () => true, request:async () => true}});
    await settle(); await settle();
    // An unpaired profile asks the broker nothing until Connect.
    assert.equal(ctx.el("status").textContent, paired ? repair : "", name);
    assert.equal(ctx.el("retry").hidden, !paired, name);
    if (paired) continue;
    await clickConnect(ctx); await settle();
    assert.equal(ctx.el("status").textContent, repair, name + ", after Connect");
  }
});

// #14996: the wider match for a stopped broker takes no other cause: each keeps its own text.
test("another cause than a stopped broker keeps its own text, and an unknown Chrome message is shown as it is", async () => {
  const shown = async answer => {
    const ctx = popup({runtime:{getManifest:() => structuredClone(manifest), sendMessage:async () => answer},
      permissions:{contains:async () => true}});
    await settle();
    return ctx.el("status").textContent;
  };
  const failed = (error, more = {}) => shown({ok:false, error, code:CODE_ID, ...more});
  assert.match(await failed("Specified native messaging host not found."), /could not reach its local service\. .* setup$/);
  assert.equal(await shown(undefined), "The Trusty Browser extension is out of date. Reload it at chrome://extensions.");
  assert.equal(await failed("Unauthorized", {reason:"host_codesign"}), "Unauthorized (host_codesign)");
  assert.match(await failed("Unauthorized", {reason:"host_parent_not_chrome"}), /relaunch Chrome .*\(host_parent_not_chrome\)$/);
  for (const unknown of ["A later Chrome says something new.", "The native host is unknown.", "AuditUnavailable"]) {
    assert.equal(await failed(unknown), unknown);
  }
});
