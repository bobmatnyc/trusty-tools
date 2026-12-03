// #12440: page_read of a streamed page in a background tab, against real Chromium and the shipped extension.
// Why: a hidden tab draws no frames, so a Suspense swap that waits on one never runs and page_read returned
//   the loading fallback. The fake-Chrome tests cannot show that Chromium draws no frame for a background tab
//   or that the read's capture makes it draw one.
// What: launches Chromium (the Playwright download CI installs, or TRUSTY_CHROMIUM) headless with a copy of the
//   extension, over --remote-debugging-pipe, and attaches only to the extension's service worker. The
//   Playwright harness of the .py tests turns on focus emulation for every page it drives, which keeps a
//   background tab drawing, so it cannot reproduce this. The worker opens streamed_fallback.html in a new
//   background tab, checks the tab is hidden and still shows the fallback a second after load, then runs
//   page_read through TrustyPages.commands, as the native port drives it. The read must return the table, and
//   the tab must stay in the background.
// Run: node --test crates/trusty-browser/tests/extension/test_streamed_read.mjs
// Test: `a background tab's read returns the streamed content, not the fallback`.
import assert from "node:assert/strict";
import {spawn} from "node:child_process";
import {cpSync, existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync} from "node:fs";
import {createServer} from "node:http";
import {homedir, tmpdir} from "node:os";
import {join} from "node:path";
import test from "node:test";
import {fileURLToPath} from "node:url";

const EXTENSION = fileURLToPath(new URL("../../extension/", import.meta.url));
const FIXTURE = fileURLToPath(new URL("fixtures/streamed_fallback.html", import.meta.url));

// The newest Playwright Chromium on this host, as `python -m playwright install chromium` lays it out.
function chromium() {
  if (process.env.TRUSTY_CHROMIUM) return process.env.TRUSTY_CHROMIUM;
  const cache = process.env.PLAYWRIGHT_BROWSERS_PATH ||
    (process.platform === "darwin" ? join(homedir(), "Library/Caches/ms-playwright") : join(homedir(), ".cache/ms-playwright"));
  if (!existsSync(cache)) return null;
  const builds = readdirSync(cache).filter(d => /^chromium-\d+$/.test(d))
    .sort((a, b) => Number(b.split("-")[1]) - Number(a.split("-")[1]));
  const inside = ["chrome-linux64/chrome", "chrome-linux/chrome",
    "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "chrome-mac/Chromium.app/Contents/MacOS/Chromium"];
  for (const build of builds) {
    for (const path of inside) if (existsSync(join(cache, build, path))) return join(cache, build, path);
  }
  return null;
}

// CDP over the pipe: NUL-terminated JSON, written to fd 3 and read from fd 4.
function pipe(proc) {
  let id = 0, buffered = Buffer.alloc(0);
  const pending = new Map();
  // A browser that exits or never starts fails every command still waiting, instead of hanging the test.
  const fail = error => { for (const waiting of pending.values()) waiting.reject(error); pending.clear(); };
  proc.on("error", fail);
  proc.on("exit", code => fail(new Error(`Chromium exited with ${code}`)));
  for (const stream of [proc.stdio[3], proc.stdio[4]]) stream.on("error", fail);
  proc.stdio[4].on("data", chunk => {
    buffered = Buffer.concat([buffered, chunk]);
    for (let end = buffered.indexOf(0); end >= 0; end = buffered.indexOf(0)) {
      const message = JSON.parse(buffered.subarray(0, end).toString("utf8"));
      buffered = buffered.subarray(end + 1);
      // A crashed or detached worker never answers; its session's commands fail rather than wait forever.
      const gone = message.method === "Inspector.targetCrashed" ? message.sessionId
        : message.method === "Target.detachedFromTarget" ? message.params.sessionId : null;
      if (gone) {
        for (const [key, waiting] of pending) {
          if (waiting.sessionId === gone) { pending.delete(key); waiting.reject(new Error(`${message.method} ${gone}`)); }
        }
      }
      const waiting = pending.get(message.id);
      if (!waiting) continue;
      pending.delete(message.id);
      if (message.error) waiting.reject(new Error(message.error.message)); else waiting.resolve(message.result);
    }
  });
  return (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    pending.set(++id, {resolve, reject, sessionId});
    proc.stdio[3].write(JSON.stringify({id, method, params, ...(sessionId ? {sessionId} : {})}) + "\0");
  });
}

const sleep = ms => new Promise(done => setTimeout(done, ms));

// The extension's service worker, attached and answering, as a CDP session id. A worker attached while it is
// still starting can crash (Inspector.targetCrashed) and then never answers, and a session on a dead worker
// reads `chrome` as undefined; so the harness lets the worker settle first, checks its globals, and retries.
async function attachWorker(send) {
  let last;
  for (let attempt = 0; attempt < 3; attempt++) {
    let worker;
    for (let i = 0; i < 150 && !worker; i++) {
      const {targetInfos} = await send("Target.getTargets");
      worker = targetInfos.find(t => t.type === "service_worker" && t.url.endsWith("/worker.js"));
      if (!worker) await sleep(100);
    }
    if (!worker) throw new Error("the extension's service worker never started");
    await sleep(1500);
    try {
      const {sessionId} = await send("Target.attachToTarget", {targetId:worker.targetId, flatten:true});
      const ready = await send("Runtime.evaluate", {returnByValue:true,
        expression:`typeof chrome?.tabs?.create === "function" && typeof TrustyPages?.commands === "function"`}, sessionId);
      if (ready.result?.value === true) return sessionId;
      last = new Error(`the worker has no chrome.tabs or TrustyPages: ${JSON.stringify(ready)}`);
    } catch (error) { last = error; }
  }
  throw last;
}

const OPEN = `async url => {
  globalThis.__qa = TrustyPages.commands({identity:async () => "qa@example.org", grant:async () => ({scope:"profile"}),
    ended:async () => {}, remember:async () => {}, originOf:async () => null});
  const tab = await chrome.tabs.create({url, active:false});
  for (let i = 0; i < 100 && (await chrome.tabs.get(tab.id)).status !== "complete"; i++) {
    await new Promise(done => setTimeout(done, 100));
  }
  // A tab still loading would hold the executeScript below until the test times out.
  if ((await chrome.tabs.get(tab.id)).status !== "complete") throw new Error("the fixture tab never finished loading");
  await new Promise(done => setTimeout(done, 1000));
  const [seen] = await chrome.scripting.executeScript({target:{tabId:tab.id},
    func:() => [document.visibilityState, document.body.innerText]});
  return {tab:tab.id, visibility:seen.result[0], text:seen.result[1]};
}`;
const READ = `async tab => {
  const ask = {id:1, op:"page_read", email:"qa@example.org", grant:"g", tab, document:null, scope_ref:null,
    max_chars:50000, viewport_only:false, include_text:true};
  let reply;
  try { reply = await __qa.command(ask); } catch (error) { reply = __qa.failure(ask, error); }
  const [after] = await chrome.scripting.executeScript({target:{tabId:tab}, func:() => document.visibilityState});
  const active = (await chrome.tabs.query({active:true})).map(t => t.id);
  return {reply, visibility:after.result, active};
}`;

const binary = chromium();
test("a background tab's read returns the streamed content, not the fallback", {timeout:60000}, async t => {
    assert.ok(binary, "no Chromium: run `python -m playwright install chromium` or set TRUSTY_CHROMIUM");
    const work = mkdtempSync(join(tmpdir(), "trusty-12440-"));
    const extension = join(work, "extension");
    cpSync(EXTENSION, extension, {recursive:true});
    const manifest = JSON.parse(readFileSync(join(extension, "manifest.json"), "utf8"));
    manifest.host_permissions = ["http://127.0.0.1/*"];
    writeFileSync(join(extension, "manifest.json"), JSON.stringify(manifest));
    const page = readFileSync(FIXTURE);
    const server = createServer((_, res) => { res.writeHead(200, {"Content-Type":"text/html; charset=utf-8"}); res.end(page); });
    await new Promise(done => server.listen(0, "127.0.0.1", done));
    const args = ["--headless=new", "--remote-debugging-pipe", `--user-data-dir=${join(work, "profile")}`,
      "--no-first-run", "--no-default-browser-check",
      // On macOS, Chromium's first cookie-store read asks the login Keychain; with no one to answer the prompt,
      // every network request waits on it and the fixture tab never loads. These keep the profile's keys local.
      "--use-mock-keychain", "--password-store=basic", `--disable-extensions-except=${extension}`,
      `--load-extension=${extension}`, ...(process.platform === "linux" ? ["--no-sandbox"] : []), "about:blank"];
    const proc = spawn(binary, args, {stdio:["ignore", "ignore", "ignore", "pipe", "pipe"]});
    // node:test does not stop a timed-out test's body; killing the browser fails every pending CDP command,
    // so the body reaches its finally and the process exits instead of hanging on a command never answered.
    t.signal.addEventListener("abort", () => proc.kill(), {once:true});
    try {
      const send = pipe(proc);
      const sessionId = await attachWorker(send);
      const run = async (fn, arg) => {
        const out = await send("Runtime.evaluate", {expression:`(${fn})(${JSON.stringify(arg)})`,
          awaitPromise:true, returnByValue:true}, sessionId);
        if (out.exceptionDetails) throw new Error(JSON.stringify(out.exceptionDetails));
        return out.result.value;
      };
      const opened = await run(OPEN, `http://127.0.0.1:${server.address().port}/`);
      // The harness must reproduce the bug's conditions, or the read below proves nothing.
      assert.equal(opened.visibility, "hidden", "the harness could not open a background tab");
      assert.match(opened.text, /Loading…/, "the swap ran without a frame forced; the harness reproduces nothing");
      const {reply, visibility, active} = await run(READ, opened.tab);
      assert.equal(reply.ok, true, JSON.stringify(reply));
      assert.match(reply.result.text, /Admin role/, JSON.stringify(reply.result.text));
      assert.doesNotMatch(reply.result.text, /Loading…/);
      assert.equal(reply.result.unpainted, undefined);
      // The read never brought the tab to the front.
      assert.equal(visibility, "hidden");
      assert.ok(!active.includes(opened.tab), JSON.stringify(active));
    } finally {
      if (proc.pid && proc.exitCode === null && proc.signalCode === null) {
        await new Promise(done => { proc.once("exit", done); proc.kill(); });
      }
      server.close();
      rmSync(work, {recursive:true, force:true});
    }
  });
