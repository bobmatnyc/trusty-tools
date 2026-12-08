// #12982: the worker keeps the asset stamp of its latest handshake and returns it to the popup in `status`.
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import test from "node:test";

import {codeFixture, settle} from "./fixture.mjs";

const STAMP = "177caef27a033774";
const expected = async f => (await f.popup({type:"status"})).expected_assets;

test("status carries the stamp of the acknowledgement and none after the port closes", async () => {
  const f = await codeFixture({stamp:STAMP, ack:false});
  assert.equal(await expected(f), null, "no handshake yet");
  await f.handshake(undefined, {assets:STAMP});
  assert.equal(await expected(f), STAMP);
  f.native.onDisconnect.fire();
  await settle();
  assert.equal(await expected(f), null, "a closed port keeps no stamp");
});

test("a new handshake drops the earlier stamp before its own acknowledgement", async () => {
  const f = await codeFixture({stamp:STAMP, ack:false});
  await f.handshake(undefined, {assets:STAMP});
  // A sign-in change reconnects: the new hello goes out and the old link's stamp is gone.
  await f.chrome.identity.onSignInChanged.fire();
  await settle();
  assert.equal(f.sent.filter(m => m.type === "hello").length, 2);
  assert.equal(await expected(f), null, "between hello and acknowledgement");
  // An acknowledgement without assets leaves the stamp unknown, never the earlier one.
  await f.handshake();
  assert.equal(await expected(f), null, "an acknowledgement without assets");
  await f.chrome.identity.onSignInChanged.fire();
  await settle();
  await f.handshake(undefined, {assets:"not a stamp"});
  assert.equal(await expected(f), null, "a malformed stamp is unknown");
});

test("a refused handshake's stamp is kept until the next hello", async () => {
  const f = await codeFixture({stamp:STAMP, ack:false});
  await f.native.onMessage.fire({ok:false, error:"Unauthorized", assets:STAMP});
  await settle();
  assert.equal(await expected(f), STAMP);
  assert.equal(f.reloads(), 0, "the matching stamp reloads nothing");
  await f.chrome.alarms.onAlarm.fire({name:"reconnect"});
  await settle();
  assert.equal(f.sent.filter(m => m.type === "hello").length, 2);
  assert.equal(await expected(f), null);
});

test("a mismatched acknowledgement still reloads the extension once and reports the stamp", async () => {
  const f = await codeFixture({stamp:STAMP, ack:false});
  await f.handshake(undefined, {assets:"0123456789abcdef"});
  assert.equal(f.reloads(), 1);
  assert.equal(await expected(f), "0123456789abcdef");
  // The hello the worker sends is unchanged: no new field reaches the daemon.
  assert.deepEqual(Object.keys(f.sent.find(m => m.type === "hello")).sort(),
    ["email", "incarnation", "nonce", "profile", "type"]);
});
