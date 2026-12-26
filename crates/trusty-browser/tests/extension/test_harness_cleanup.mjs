// #14416: how `withChromium` ends the browser and removes its profile, with small stand-in processes, no browser.
// Why: a helper process that outlived the browser failed passing tests with ENOTEMPTY, and that error could hide
//   the test's own.
// What: runs the real harness against lib/stand_in_browser.mjs; see there for the cases.
// Run: node --test crates/trusty-browser/tests/extension/test_harness_cleanup.mjs
import assert from "node:assert/strict";
import {execFileSync, spawn} from "node:child_process";
import {chmodSync, existsSync, mkdtempSync, readFileSync, rmSync} from "node:fs";
import {tmpdir} from "node:os";
import {dirname, join} from "node:path";
import test from "node:test";
import {fileURLToPath} from "node:url";
import {withChromium} from "./lib/chromium.mjs";

const STAND_IN = fileURLToPath(new URL("./lib/stand_in_browser.mjs", import.meta.url));
const FIXTURE = fileURLToPath(new URL("./fixtures/background_click.html", import.meta.url));
const LIMIT = 3000;

function running(pid) {
  try { process.kill(pid, 0); return true; } catch { return false; }
}

// One harness run against the stand-in; answers its error, what was left behind, and what went to stderr.
async function harness(t, mode, body = async () => {}) {
  const out = mkdtempSync(join(tmpdir(), "harness-cleanup-"));
  Object.assign(process.env, {TRUSTY_CHROMIUM:STAND_IN, STAND_IN:mode, STAND_IN_OUT:out});
  const read = name => existsSync(join(out, name)) ? readFileSync(join(out, name), "utf8") : "";
  const pids = () => read("pids").split("\n").filter(Boolean).map(Number);
  t.after(async () => {
    for (const pid of pids().filter(running)) process.kill(pid, "SIGKILL");
    await new Promise(done => setTimeout(done, 200));
    const profile = read("profile");
    if (existsSync(join(profile, "Default"))) chmodSync(join(profile, "Default"), 0o700);
    if (profile) rmSync(dirname(profile), {recursive:true, force:true});
    rmSync(out, {recursive:true, force:true});
  });
  const stderr = t.mock.method(console, "error", () => {});
  const error = await withChromium(t, FIXTURE, body, {limit:LIMIT}).then(() => null, e => e);
  assert.ok(pids().length, "the stand-in never ran");
  return {error, pids:pids(), alive:pids().filter(running), writer:read("writer"), removed:!existsSync(dirname(read("profile"))),
    stderr:stderr.mock.calls.map(c => c.arguments.join(" ")).join("\n")};
}

for (const mode of ["group", "escaped"]) {
  test(`the profile outlives a helper still writing it (${mode})`, {timeout:20000}, async t => {
    const seen = await harness(t, mode);
    assert.equal(seen.error, null);
    assert.equal(seen.writer, "wrote to the end");
    assert.deepEqual(seen.alive, []);
    assert.ok(seen.removed, "the profile is left behind");
  });
}

for (const mode of ["stuck", "hang"]) {
  test(`a process that never exits fails the test by name and is ended (${mode})`, {timeout:20000}, async t => {
    const seen = await harness(t, mode);
    assert.match(String(seen.error?.message), /still running 3000 ms after the close/);
    assert.match(seen.error.message, new RegExp(`^  ${seen.pids[0]} .*stand_in_browser\\.mjs`, "m"));
    assert.deepEqual(seen.alive, []);
    assert.ok(seen.removed, "the profile is left behind");
  });
}

// Root deletes a sealed directory, so that case needs an ordinary user.
for (const [mode, cleanup] of [["sealed", /EACCES|EPERM|ENOTEMPTY/], ["stuck", /still running 3000 ms after the close/]]) {
  test(`a cleanup error does not replace the test's own (${mode})`,
    {timeout:20000, skip:mode === "sealed" && process.getuid() === 0}, async t => {
      const own = new Error("the test's own error");
      const seen = await harness(t, mode, async () => { throw own; });
      assert.equal(seen.error, own);
      assert.match(seen.stderr, cleanup);
      assert.ok(seen.stderr.includes(t.name), seen.stderr);
    });
}

test("a cleanup error alone fails the test", {timeout:20000, skip:process.getuid() === 0}, async t => {
  const seen = await harness(t, "sealed");
  assert.match(String(seen.error?.code), /EACCES|EPERM|ENOTEMPTY/);
});

test("a finished process not yet reaped does not count as running", {timeout:20000}, async t => {
  const {browserProcesses} = await import("./lib/cleanup.mjs");
  // `exec` replaces the shell that would have reaped its background child, so the child stays a zombie.
  const parent = spawn("/bin/sh", ["-c", "/bin/sleep 0 & exec /bin/sleep 30"], {detached:true, stdio:"ignore"});
  t.after(() => parent.kill("SIGKILL"));
  const zombie = () => execFileSync("ps", ["-A", "-o", "ppid=", "-o", "pgid=", "-o", "stat="], {encoding:"utf8"}).split("\n")
    .some(line => new RegExp(`^\\s*${parent.pid}\\s+${parent.pid}\\s+Z`).test(line));
  for (let i = 0; i < 100 && !zombie(); i++) await new Promise(done => setTimeout(done, 50));
  assert.ok(zombie(), "no zombie in the group");
  assert.deepEqual(browserProcesses(parent.pid, "/no/such/profile").map(p => p.pid), [parent.pid]);
});
