// Worker grant table across a quiet broker link (#11570): only the broker ends a grant.
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import test from "node:test";

import {codeFixture, connectGrant, plain, settle} from "./fixture.mjs";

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

// #12246: the owner's typing grant is made by a click in the action popup, never from a tab.
test("a typing grant is created only from the action popup", async () => {
  const f = await codeFixture();
  await connectGrant(f);
  const typing = [];
  f.setBroker(msg => {
    if (msg.op === "typing_grant") { typing.push(msg); return {ok:true, grant:"t-000000000001", site:msg.site}; }
    if (msg.op === "typing_grants") return {ok:true, grants:typing.map(m => ({grant:"t-000000000001", site:m.site}))};
    if (msg.op === "revoke_typing_grant") return {ok:true, revoked:1};
    return f.fakeBroker(msg);
  });
  const id = f.chrome.runtime.id, url = "chrome-extension://" + id + "/setup.html";
  const fromTab = await new Promise(resolve =>
    f.chrome.runtime.onMessage.fire({type:"typing_grant", site:"https://a.test"}, {id, url, tab:{id:7}}, resolve));
  assert.deepEqual(plain(fromTab), {ok:false, error:"InvalidRequest"});
  assert.equal(typing.length, 0);
  const made = await f.popup({type:"typing_grant", site:"https://a.test"});
  assert.deepEqual(made, {ok:true, grant:"t-000000000001", site:"https://a.test"});
  assert.deepEqual(Object.keys(typing[0]).sort(), ["email","key","op","profile","site"]);
  const listed = await f.popup({type:"typing_grants"});
  assert.deepEqual(listed, {ok:true, grants:[{grant:"t-000000000001", site:"https://a.test"}]});
  const revoked = await f.popup({type:"revoke_typing_grant", grant:"t-000000000001"});
  assert.deepEqual(revoked, {ok:true, revoked:1});
  const bad = await f.popup({type:"typing_grant"});
  assert.equal(bad.ok, false);
});
