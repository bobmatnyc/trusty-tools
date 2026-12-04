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
