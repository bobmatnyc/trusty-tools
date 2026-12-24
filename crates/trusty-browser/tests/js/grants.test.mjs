// Worker grant table across a quiet broker link (#11570): only the broker ends a grant.
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import test from "node:test";

import {ENROLLED, codeFixture, connectGrant, plain, settle} from "./fixture.mjs";

// The native port closes and the broker stays silent for 31 minutes while the browser stays open.
const quiet = async f => {
  f.native.onDisconnect.fire();
  await settle();
  // Far past the 105 s quiet period the worker used to wipe its table after (b67da998cf).
  f.sessionStore.offline_since = Date.now() - 31 * 60 * 1000;
  await f.chrome.alarms.onAlarm.fire({name:"reconnect"});
  await settle();
};

test("a quiet broker link alone never ends a grant while the browser is open", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  const removed = f.perms.removed;
  await quiet(f);
  assert.deepEqual([f.perms.held, f.perms.removed, Object.keys(f.table())], [true, removed, [grant]]);
  // The broker answers again and still lists the grant: it works, with no UnknownGrant.
  await f.handshake();
  const r = await f.command("page_tabs", {grant});
  assert.equal(r.ok, true, JSON.stringify(r));
  assert.deepEqual([f.perms.held, Object.keys(f.table())], [true, [grant]]);
});

test("a broker that returns without the grant ends the row and the permission", async () => {
  const f = await codeFixture();
  const {grant} = await connectGrant(f);
  await quiet(f);
  // A browser restart or a rejected grant store: the acknowledgement lists nothing live.
  f.live.grants = [];
  await f.handshake([]);
  assert.deepEqual([f.perms.held, f.table()], [false, {}]);
  const r = await f.command("page_tabs", {grant});
  assert.equal(r.error, "UnknownGrant", JSON.stringify(r));
});

// #12437: the per-site typing grant is gone; the popup channel answers none of its verbs and the broker
//   never sees one.
test("no typing-grant verb is answered on the popup channel", async () => {
  const f = await codeFixture();
  await connectGrant(f);
  const seen = [];
  f.setBroker(msg => { seen.push(msg.op); return f.fakeBroker(msg); });
  for (const type of ["typing_grant","typing_grants","revoke_typing_grant","revoke_typing_grants"]) {
    await assert.rejects(f.popup({type, site:"https://a.test", grant:"t-000000000001"}), /port closed/, type);
  }
  assert.deepEqual(seen.filter(op => op.includes("typing")), []);
});

// #12437: a profile upgraded from a build with per-site access still held the site's host permission (the
//   owner's profile: a per-site grant beside https://*/*) and the removed site enrollment's
//   state. The worker's start removes both and keeps what the manifest declares.
const SITE = "https://intranet.example/*";
const PENDING = {pending:{profile:"p-old", key:"c".repeat(64), email:"qa@example.org", workflow:"w", previous_version:"0.1.0"}};
// A grant the broker still lists across the worker's restart, so the acknowledgement keeps https://*/*.
const standing = () => ({session:{grants:{"g-000000000009":{scope:"profile", tab:null}}},
  live:[{grant:"g-000000000009", scope:"profile", state:"active", idle_s:0}]});

test("an upgrade revokes the old per-site grants and clears their state", async () => {
  const f = await codeFixture({...standing(), held:true, origins:[SITE], scripts:["site-0123abcd"],
    local:{...ENROLLED, ...PENDING}});
  assert.deepEqual((await f.chrome.permissions.getAll()).origins, ["https://*/*"]);
  assert.deepEqual([f.perms.held, f.perms.removed], [true, 0]);
  assert.deepEqual([f.localStore.pending, f.localStore.enrollment], [undefined, ENROLLED.enrollment]);
  assert.deepEqual([f.registered, f.logs], [[], []]);
  // The kept credential still connects.
  const {grant} = await connectGrant(f);
  assert.equal((await f.command("page_tabs", {grant})).ok, true);
});

test("a refused revoke is reported and the worker still connects", async () => {
  const f = await codeFixture({origins:[SITE, "https://old.example/*"], refuse:[SITE]});
  assert.deepEqual((await f.chrome.permissions.getAll()).origins, [SITE]);
  assert.equal(f.logs.length, 1, JSON.stringify(f.logs));
  assert.match(f.logs[0], /intranet\.example/);
  assert.equal(f.sent.some(m => m.type === "hello"), true);
  const {grant} = await connectGrant(f);
  assert.equal((await f.command("page_tabs", {grant})).ok, true);
});

test("a profile with no per-site state starts with nothing removed and nothing logged", async () => {
  const f = await codeFixture({...standing(), held:true});
  assert.deepEqual([f.perms.held, f.perms.removed, f.logs], [true, 0, []]);
  assert.deepEqual(f.localStore, plain(ENROLLED));
});

// #12619: Connect's reach includes loopback http, so a worker start keeps it, and the last grant's end drops it
//   with https://*/*.
test("the loopback reach outlives a worker start and ends with the last grant", async () => {
  const LOOPBACK = ["http://127.0.0.1/*", "http://localhost/*"];
  const f = await codeFixture({...standing(), held:true, origins:LOOPBACK});
  assert.deepEqual([(await f.chrome.permissions.getAll()).origins, f.logs], [["https://*/*", ...LOOPBACK], []]);
  await f.brokerEnds("g-000000000009");
  assert.deepEqual([f.perms.held, (await f.chrome.permissions.getAll()).origins], [false, []]);
});

// #12639: a release install republishes the assets and the worker reloads itself (#11363). Chrome clears
//   storage.session; the incarnation handoff keeps the browser's grant at the broker, and the worker must keep
//   its row too. A missing row answered UnknownGrant, the broker then ended the grant and the host reach left
//   every tab, so an agent's next tab, in any window, had access:false.
// `live` overrides the broker's list at the new worker's acknowledgement (the grant ended meanwhile).
const reloaded = async ({age = 0, live = null, tabs, origins} = {}) => {
  const before = await codeFixture();
  const {grant} = await connectGrant(before);
  // The broker restarts on the new assets and reports their stamp; the worker reloads once.
  await quiet(before);
  await before.handshake(undefined, {assets:"ffffffffffffffff"});
  assert.equal(before.reloads(), 1);
  const local = structuredClone(before.localStore);
  local.reload_incarnation.at -= age;
  // The new worker run: storage.session is empty; the host reach and the broker's grant remain.
  const f = await codeFixture({local, incarnation:null, held:true, live:live ?? before.live.grants, tabs, origins});
  f.chrome.tabs.create = async ({url, active}) => {
    f.tabs.set(12, {doc:"doc-12", origin:new URL(url).origin, title:"New", active});
    return {id:12, windowId:1};
  };
  return {f, grant};
};
// The broker's answer to a page op the worker refused UnknownGrant: it ends the grant (pages_ops::send).
const asBroker = async (f, grant, reply) => {
  if (reply.error === "UnknownGrant") await f.brokerEnds(grant, "browser_gone");
  return reply;
};

test("a self-reload keeps the grant, so existing and new tabs keep their access", async () => {
  const {f, grant} = await reloaded();
  const tabs = await asBroker(f, grant, await f.command("page_tabs", {grant}));
  assert.equal(tabs.ok, true, JSON.stringify(tabs) + " host reach held: " + f.perms.held);
  assert.ok(tabs.result.tabs.every(t => t.access === true), JSON.stringify(tabs.result.tabs));
  const opened = await asBroker(f, grant, await f.command("page_open_tab", {grant, url:"https://a.test/new"}));
  assert.equal(opened.ok, true, JSON.stringify(opened));
  assert.equal(opened.result.access, true, JSON.stringify(opened.result));
  assert.deepEqual([f.perms.held, Object.keys(f.table())], [true, [grant]]);
  // The handoff is spent: a later start finds nothing to restore.
  assert.equal(f.localStore.reload_incarnation, undefined);
});

// #12639 AC1: the owner's tab on a loopback origin has access; a tab an agent opens on that origin in the same
//   window has it too, and neither the owner nor the agent clicks Connect again after the reload.
test("a tab opened on the owner's loopback origin after a self-reload has the owner's access", async () => {
  const origin = "http://127.0.0.1:7890";
  const {f, grant} = await reloaded({tabs:{7:{origin, title:"Console", active:true}},
    origins:["http://127.0.0.1/*", "http://localhost/*"]});
  const before = await asBroker(f, grant, await f.command("page_tabs", {grant}));
  assert.deepEqual(before.result.tabs.map(t => [t.tab, t.access, t.origin]), [[7, true, origin]], JSON.stringify(before));
  const opened = await asBroker(f, grant, await f.command("page_open_tab", {grant, url:origin + "/app"}));
  assert.equal(opened.ok, true, JSON.stringify(opened));
  assert.deepEqual([opened.result.access, opened.result.origin], [true, origin], JSON.stringify(opened.result));
  const after = await f.command("page_tabs", {grant});
  assert.deepEqual(after.result.tabs.map(t => [t.tab, t.window, t.access, t.origin]),
    [[7, 1, true, origin], [12, 1, true, origin]], JSON.stringify(after));
  // No second Connect: the new worker asked Chrome for nothing, and the grant is the one the broker listed.
  assert.deepEqual([f.perms.requested, Object.keys(f.table())], [0, [grant]]);
});

test("a stale reload handoff restores no grant row", async () => {
  const {f, grant} = await reloaded({age:61000});
  assert.deepEqual(f.table(), {});
  const r = await f.command("page_tabs", {grant});
  assert.equal(r.error, "UnknownGrant", JSON.stringify(r));
});

// #12639: the handoff sits in extension local storage, so the worker restores only rows of the table's own shape.
test("a reload handoff restores only well-formed grant rows", async () => {
  const CASES = [
    // [grant id, handed row, restored row or null]
    ["g-00000000000a", {scope:"profile", tab:null}, {scope:"profile", tab:null}],
    ["g-00000000000b", {scope:"tab", tab:7}, {scope:"tab", tab:7}],
    ["g-00000000000c", {scope:"profile", tab:null, extra:"x"}, {scope:"profile", tab:null}],
    ["bad-id", {scope:"profile", tab:null}, null],
    ["g-00000000000d", {scope:"x", tab:null}, null],
    ["g-00000000000e", {scope:"tab", tab:"7"}, null],
    ["g-00000000000f", {scope:"profile", tab:7}, null],
    ["g-000000000010", null, null],
  ];
  const grants = Object.fromEntries(CASES.map(([id, row]) => [id, row]));
  const local = {...structuredClone(ENROLLED), reload_incarnation:{incarnation:"epoch-1", at:Date.now(), grants}};
  // No acknowledgement yet: the table is what the start restored, before any prune.
  const f = await codeFixture({local, incarnation:null, held:true, ack:false});
  const expected = Object.fromEntries(CASES.filter(([, , kept]) => kept).map(([id, , kept]) => [id, kept]));
  assert.deepEqual(f.table(), expected);
  assert.equal(f.sessionStore.incarnation, "epoch-1");
});

// #12639: a grant the broker ended while the worker reloaded is pruned at the acknowledgement, with the reach.
test("a restored row the broker no longer lists is pruned and the host reach dropped", async () => {
  const {f, grant} = await reloaded({live:[]});
  assert.deepEqual([f.table(), f.perms.held], [{}, false]);
  const r = await f.command("page_tabs", {grant});
  assert.equal(r.error, "UnknownGrant", JSON.stringify(r));
});
