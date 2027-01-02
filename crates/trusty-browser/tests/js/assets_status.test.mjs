// #12982: the worker keeps the asset stamp of its latest handshake and returns it to the popup in `status`.
// Run: node --test crates/trusty-browser/tests/js/*.test.mjs
import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {readFile, readdir} from "node:fs/promises";
import {join, relative} from "node:path";
import test from "node:test";
import {fileURLToPath} from "node:url";

import {codeFixture, connectGrant, settle} from "./fixture.mjs";

const STAMP = "aaaaaaaaaaaaaaaa";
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

test("a link the worker drops itself keeps no stamp", async () => {
  const f = await codeFixture({stamp:STAMP, ack:false, live:[{grant:"g-000000000001", scope:"profile", state:"active", idle_s:0}]});
  await f.handshake(undefined, {assets:STAMP});
  assert.equal(await expected(f), STAMP);
  // A message with no id raises Unexpected message; the worker closes the port, and Chrome fires no onDisconnect.
  await f.native.onMessage.fire({op:"page_tabs"});
  await settle();
  assert.equal(f.native.closed, true);
  assert.equal(f.sent.filter(m => m.type === "hello").length, 1, "no new hello yet");
  const status = await f.popup({type:"status"});
  assert.deepEqual([status.connected, status.expected_assets], ["g-000000000001", null]);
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

// #14980: `trusty-browser check` asks which version Chrome has loaded.
test("link_check answers the loaded version and asks no tab", async () => {
  const f = await codeFixture({stamp:STAMP});
  const {grant} = await connectGrant(f);
  const before = [f.queries.length, f.ran.length, f.injected.length, f.cdp.length, f.updates.length];
  const reply = await f.command("link_check", {grant});
  const {email} = f.sent.find(m => m.type === "hello");
  const {code} = await f.popup({type:"status"});
  assert.match(code, /^[0-9a-f]{16}$/);
  assert.deepEqual(reply, {id:reply.id, ok:true, email, result:{version:"0.2.0+" + STAMP, code}});
  assert.deepEqual([f.queries.length, f.ran.length, f.injected.length, f.cdp.length, f.updates.length], before);
  assert.deepEqual(f.table()[grant], {scope:"profile", tab:null}, "the grant stays as it was");
  // A folder nobody stamped has the manifest version alone.
  f.chrome.runtime.getManifest = () => ({version:"0.2.0"});
  assert.deepEqual((await f.command("link_check", {grant})).result, {version:"0.2.0", code});
});

// #15003: after an upgrade with Chrome closed, the code of the earlier version answers under the new manifest.
test("older code under the new manifest answers link_check with another id than the current code", async () => {
  const older = (file, text) => file === "worker.js"
    ? text.replace(/^const CODE_ID = "[0-9a-f]{16}";$/m, 'const CODE_ID = "0123456789abcdef";') : text;
  const answers = [];
  for (const patch of [undefined, older]) {
    const f = await codeFixture({stamp:STAMP, patch});
    const {grant} = await connectGrant(f);
    const {result} = await f.command("link_check", {grant});
    assert.equal(result.version, "0.2.0+" + STAMP);
    answers.push({...result, same:result.code === (await f.popup({type:"status"})).code});
  }
  assert.notDeepEqual(answers[1], answers[0], "the same answer, so `check` calls the older code current");
  assert.deepEqual(answers.map(a => a.same), [true, true], "the popup and `check` get one id");
  assert.equal(answers[1].code, "0123456789abcdef");
});

test("link_check needs a known grant and no other field", async () => {
  const f = await codeFixture({stamp:STAMP});
  const {grant} = await connectGrant(f);
  for (const [fields, error] of [[{grant:"g-0000000000ff"}, "UnknownGrant"], [{grant, tab:7}, "InvalidRequest"]]) {
    const reply = await f.command("link_check", fields);
    assert.deepEqual(reply, {id:reply.id, ok:false, error});
  }
  assert.equal((await f.command("a_later_op", {grant})).error, "InvalidOperation", "how an older worker answers");
});

// #14662: CODE_ID proves which files the running worker came from, so it must change with every extension file.
test("CODE_ID in worker.js and setup.js is the hash of the extension files", async () => {
  const root = fileURLToPath(new URL("../../extension/", import.meta.url));
  const line = /^const CODE_ID = "([0-9a-f]{16})";$/m;
  const entries = await readdir(root, {recursive:true, withFileTypes:true});
  const paths = entries.filter(e => e.isFile() && e.name !== ".DS_Store")
    .map(e => relative(root, join(e.parentPath, e.name))).sort();
  const sha = data => createHash("sha256").update(data).digest("hex");
  const held = {}, sums = [];
  for (const path of paths) {
    let data = await readFile(join(root, path));
    if (path === "worker.js" || path === "setup.js") {
      const text = data.toString("utf8");
      held[path] = text.match(line)?.[1];
      data = text.replace(line, "");
    }
    sums.push(path + "\0" + sha(data) + "\n");
  }
  const id = sha(sums.join("")).slice(0, 16);
  assert.deepEqual(held, {"setup.js":id, "worker.js":id}, `set CODE_ID to "${id}" in worker.js and setup.js`);
});

test("every status answer carries the worker's CODE_ID, a failed one too, and no other answer does", async () => {
  const f = await codeFixture({stamp:STAMP});
  const {code} = await f.popup({type:"status"});
  assert.match(code ?? "", /^[0-9a-f]{16}$/);
  assert.equal("code" in await f.popup({type:"grants"}), false);
  f.setBroker(() => "disconnect");
  const failed = await f.popup({type:"status"});
  assert.deepEqual([failed.ok, failed.code], [false, code]);
});

// #11529 with #14662: a refusal's stamp stays until the next hello, so a retry whose port does not open leaves a
//   stamp and a pairing failure together; neither a grant list that fails nor one that answers drops a field.
test("a status answer carries the stamp, the CODE_ID and the pairing failure together, a failed one too", async () => {
  const f = await codeFixture({stamp:STAMP, ack:false, live:[{grant:"g-000000000001", scope:"profile", state:"active", idle_s:0}]});
  const {code} = await f.popup({type:"status"});
  await f.native.onMessage.fire({ok:false, error:"Unauthorized", assets:STAMP});
  await settle();
  const open = f.chrome.runtime.connectNative;
  f.chrome.runtime.connectNative = name => {
    if (name === "com.trusty.browser") throw new Error("Specified native messaging host not found.");
    return open(name);
  };
  await f.chrome.alarms.onAlarm.fire({name:"reconnect"});
  await settle();
  const all = {expected_assets:STAMP, code, pairing_error:"Pairing failed (Specified native messaging host not found.)."
    + " After an upgrade, reload the extension at chrome://extensions."};
  assert.match(code, /^[0-9a-f]{16}$/);
  const {ok, connected, expected_assets, pairing_error, ...rest} = await f.popup({type:"status"});
  assert.deepEqual([ok, connected, {expected_assets, code:rest.code, pairing_error}], [true, "g-000000000001", all]);
  f.setBroker(() => "disconnect");
  assert.deepEqual(await f.popup({type:"status"}), {ok:false, error:"Enrollment disconnected", ...all});
});
