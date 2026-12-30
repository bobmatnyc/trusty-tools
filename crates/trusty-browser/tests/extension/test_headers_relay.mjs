// #14102: the browser end of the live site check never outlives a browser that hangs.
// Why: headers_relay.mjs is a child of a Rust test; a command Chromium never answers would leave both running.
// What: starts the relay with a short limit, stops its Chromium with SIGSTOP, which is a browser that answers
//   neither a command nor SIGTERM, and asks for a load. The relay must end by itself, and Chromium with it.
//   A relay that is killed cannot clean up; Chromium, in a process group of its own, must end with the pipe.
// Run: node --test crates/trusty-browser/tests/extension/test_headers_relay.mjs
// Test: `a browser that hangs is stopped, and the relay ends`, `a killed relay leaves no browser`.
import assert from "node:assert/strict";
import {execFileSync, spawn} from "node:child_process";
import {once} from "node:events";
import {rmSync} from "node:fs";
import {createInterface} from "node:readline";
import test from "node:test";
import {fileURLToPath} from "node:url";

const RELAY = fileURLToPath(new URL("lib/headers_relay.mjs", import.meta.url));
// A negative pid asks for a whole process group.
const alive = pid => { try { process.kill(pid, 0); return true; } catch { return false; } };

// A relay with its Chromium up: `browser` is Chromium's pid and, since it is launched detached, its process group.
async function start(t) {
  const relay = spawn(process.execPath, [RELAY, "1000"], {stdio:["pipe", "pipe", "pipe"]});
  const ended = once(relay, "exit");
  let browser, said = "";
  t.after(() => { for (const pid of [browser && -browser, relay.exitCode === null && relay.signalCode === null && relay.pid]) if (pid && alive(pid)) process.kill(pid, "SIGKILL"); });
  relay.stderr.on("data", chunk => { said += chunk; });
  const lines = createInterface({input:relay.stdout})[Symbol.asyncIterator]();
  const first = await lines.next();
  assert.ok(!first.done, said);
  const {listed} = JSON.parse(first.value);
  const children = execFileSync("pgrep", ["-P", String(relay.pid)], {encoding:"utf8"}).trim().split("\n");
  assert.equal(children.length, 1, "the relay's one child is Chromium");
  browser = Number(children[0]);
  return {relay, ended, browser, listed, said:() => said};
}

test("a killed relay leaves no browser", {timeout:120000}, async t => {
  const {relay, ended, browser} = await start(t);
  const args = execFileSync("ps", ["-ww", "-o", "args=", "-p", String(browser)], {encoding:"utf8"});
  const [, work] = /--user-data-dir=(\S*trusty-browser-chromium-\w+)\/profile/.exec(args);
  relay.kill("SIGKILL");
  await ended;
  for (let i = 0; i < 100 && alive(-browser); i++) await new Promise(done => setTimeout(done, 100));
  assert.equal(alive(-browser), false, "a process of Chromium is still there");
  rmSync(work, {recursive:true, force:true});
});

test("a browser that hangs is stopped, and the relay ends", {timeout:120000}, async t => {
  const {relay, ended, browser, listed, said} = await start(t);
  process.kill(browser, "SIGSTOP");
  const from = Date.now();
  relay.stdin.write(JSON.stringify({go:listed}) + "\n");
  const [code] = await ended;
  assert.equal(code, 1, said());
  assert.ok(Date.now() - from >= 1000, "it ended before the limit");
  assert.match(said(), /a load took over 1000 ms/);
  assert.equal(alive(-browser), false, "a process of Chromium is still there");
});
