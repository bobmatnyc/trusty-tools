// Real-Chromium harness for the extension's worker (#12440, #12660), shared by test_streamed_read.mjs,
// test_background_click.mjs and test_architect_panel.mjs. Lives under lib/ so `node --test tests/extension/*.mjs` does not run it as a test.
// Why: the fake-Chrome tests cannot show what Chromium does with a background tab (no frames drawn).
// What: `withChromium` launches Chromium (the Playwright download CI installs, or TRUSTY_CHROMIUM) headless
//   with a copy of the extension granted `http://127.0.0.1/*`, serves one fixture page on loopback, attaches to
//   the extension's service worker over --remote-debugging-pipe and hands the body `run(fn, arg)`, which
//   evaluates `fn(arg)` in the worker, and `openPage(file, width, height)` for an extension page (#13420).
//   The page's `cdp(method, params)` sends it real keys, a color scheme or a screenshot (#13300).
//   `press(url, {x, y})` is the user's mouse on the tab at `url`, sent past the extension's own debugger (#12983).
//   `shoot(url, clip)` is what the user sees of that tab.
//   `restartWorker()` stops the worker, wakes it and hands back the new one's `run` (#14102). `prelude` is source
//   that runs first in every worker of the copy; `hosts` replaces the granted hosts; `serve(req, res)` answers
//   every request in place of the fixture page (#14546). The
//   browser, server and copy are removed afterwards.
// Test: `a background tab's read returns the streamed content, not the fallback`,
//   `a trusted click lands on a link and a button in a background tab`,
//   `a new reply scrolls into view when the list is at the bottom`.
import assert from "node:assert/strict";
import {spawn} from "node:child_process";
import {cpSync, existsSync, mkdtempSync, readFileSync, readdirSync, writeFileSync} from "node:fs";
import {createServer} from "node:http";
import {homedir, tmpdir} from "node:os";
import {join} from "node:path";
import {fileURLToPath} from "node:url";
import {closeBrowser} from "./cleanup.mjs";

const EXTENSION = fileURLToPath(new URL("../../../extension/", import.meta.url));

// The newest Playwright Chromium on this host, as `python -m playwright install chromium` lays it out.
export function chromium() {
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

export const sleep = ms => new Promise(done => setTimeout(done, ms));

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

// Opens `url` in a new background tab, as page_open_tab does, and waits for it to load and sit a second.
// Installs `__qa`, TrustyPages.commands over a fake profile grant, for the page ops the test sends.
export const OPEN = `async url => {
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

// #12440: a background tab's page_read refuses NotPainted, reason timed_out, when its forced frame outlasts the
//   2 s bound, as on a slow CI host. `paintedRead` runs `script` with `arg` and reads again only while the reply
//   is that refusal, at most PAINT_READS times. It returns the last result and every reply, so a caller asserts
//   on the last one and prints them all; any other reply, a refusal included, ends the loop at once.
export const PAINT_READS = 10;
export async function paintedRead(run, script, arg) {
  const replies = [];
  let seen;
  do {
    seen = await run(script, arg);
    replies.push(seen.reply);
  } while (replies.length < PAINT_READS && seen.reply.error === "NotPainted" && seen.reply.reason === "timed_out");
  return {seen, replies, all:JSON.stringify(replies)};
}

// `limit` is how long the browser and its helpers may take to exit, in ms, before the test fails (#14416).
export async function withChromium(t, fixture, body,
  {prelude = "", hosts = ["http://127.0.0.1/*"], limit = 10000, serve = null} = {}) {
  const binary = chromium();
  assert.ok(binary, "no Chromium: run `python -m playwright install chromium` or set TRUSTY_CHROMIUM");
  const work = mkdtempSync(join(tmpdir(), "trusty-browser-chromium-"));
  const extension = join(work, "extension");
  cpSync(EXTENSION, extension, {recursive:true});
  const manifest = JSON.parse(readFileSync(join(extension, "manifest.json"), "utf8"));
  manifest.host_permissions = hosts;
  writeFileSync(join(extension, "manifest.json"), JSON.stringify(manifest));
  const worker = join(extension, "worker.js");
  if (prelude) writeFileSync(worker, prelude + "\n" + readFileSync(worker, "utf8"));
  const page = serve ? null : readFileSync(fixture);
  const server = createServer(serve ?? ((_, res) => { res.writeHead(200, {"Content-Type":"text/html; charset=utf-8"}); res.end(page); }));
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const args = ["--headless=new", "--remote-debugging-pipe", `--user-data-dir=${join(work, "profile")}`,
    "--no-first-run", "--no-default-browser-check",
    // On macOS, Chromium's first cookie-store read asks the login Keychain; with no one to answer the prompt,
    // every network request waits on it and the fixture tab never loads. These keep the profile's keys local.
    "--use-mock-keychain", "--password-store=basic", `--disable-extensions-except=${extension}`,
    `--load-extension=${extension}`, ...(process.platform === "linux" ? ["--no-sandbox"] : []), "about:blank"];
  // #14416: detached makes the browser lead a process group, by which closeBrowser finds its helpers.
  const proc = spawn(binary, args, {detached:true, stdio:["ignore", "ignore", "ignore", "pipe", "pipe"]});
  // node:test does not stop a timed-out test's body; killing the browser fails every pending CDP command,
  // so the body reaches its finally and the process exits instead of hanging on a command never answered.
  // #14102: a browser that hangs does not answer SIGTERM either, so SIGKILL follows. The signal also
  //   aborts after a test that passed, but then closeBrowser has ended the browser or reported it.
  t.signal.addEventListener("abort", () => setTimeout(() => proc.kill("SIGKILL"), 5000).unref(), {once:true});
  t.signal.addEventListener("abort", () => proc.kill(), {once:true});
  let failed = false;
  try {
    const send = pipe(proc);
    const sessionId = await attachWorker(send);
    const runIn = session => async (fn, arg) => {
      const out = await send("Runtime.evaluate", {expression:`(${fn})(${JSON.stringify(arg)})`,
        awaitPromise:true, returnByValue:true}, session);
      if (out.exceptionDetails) throw new Error(JSON.stringify(out.exceptionDetails));
      return out.result.value;
    };
    const run = runIn(sessionId);
    // #13420: one of the extension's own pages in a foreground tab; answers its `run` and a `reload`.
    const openPage = async (file, width, height) => {
      const target = await send("Target.createTarget", {url:await run("f => chrome.runtime.getURL(f)", file)});
      const page = (await send("Target.attachToTarget", {targetId:target.targetId, flatten:true})).sessionId;
      await send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor:1, mobile:false}, page);
      const inPage = runIn(page);
      // `__left` marks the document being left, so the wait cannot take it for the new one.
      const loaded = async () => {
        for (let i = 0; i < 100; i++) {
          if (await inPage(`() => !window.__left && location.protocol === "chrome-extension:" && document.readyState === "complete"`)
            .catch(() => false)) return;
          await sleep(50);
        }
        throw new Error(file + " never loaded");
      };
      await loaded();
      // `onLoad` runs `source` before the page's own scripts at each later load.
      return {run:inPage, cdp:(method, params) => send(method, params, page), onLoad:async source => {
        await send("Page.enable", {}, page);
        await send("Page.addScriptToEvaluateOnNewDocument", {source}, page);
      }, reload:async () => {
        await inPage("() => { window.__left = true; }");
        await send("Page.reload", {}, page);
        await loaded();
      }};
    };
    // A picture of the box `clip` of the tab at `url`, as a base64 PNG; no debugger bar, no concealed marks (#12983).
    const shoot = async (url, {x, y, width, height}) => {
      const target = (await send("Target.getTargets")).targetInfos.find(info => info.type === "page" && info.url === new URL(url).href);
      const session = (await send("Target.attachToTarget", {targetId:target.targetId, flatten:true})).sessionId;
      try {
        return (await send("Page.captureScreenshot", {format:"png", clip:{x, y, width, height, scale:1}}, session)).data;
      } finally { await send("Target.detachFromTarget", {sessionId:session}).catch(() => {}); }
    };
    // `touch`: a finger; `held`: how long it is down, in ms; null leaves it down;
    //   `twice`: a mouse presses again that many ms after its release, as in a double-click.
    const press = async (url, {x, y}, {touch = false, held = 0, twice = null} = {}) => {
      const target = (await send("Target.getTargets")).targetInfos.find(info => info.type === "page" && info.url === new URL(url).href);
      const session = (await send("Target.attachToTarget", {targetId:target.targetId, flatten:true})).sessionId;
      for (const [type, finger] of [["mousePressed", "touchStart"], ["mouseReleased", "touchEnd"]]) {
        if (finger === "touchEnd" && held === null) return;
        if (finger === "touchEnd") await sleep(held);
        if (touch) await send("Input.dispatchTouchEvent", {type:finger, touchPoints:finger === "touchStart" ? [{x, y}] : []}, session);
        else await send("Input.dispatchMouseEvent", {type, x, y, button:"left", clickCount:1}, session);
      }
      if (twice !== null) {
        await sleep(twice);
        for (const type of ["mousePressed", "mouseReleased"]) await send("Input.dispatchMouseEvent", {type, x, y, button:"left", clickCount:2}, session);
      }
      await send("Target.detachFromTarget", {sessionId:session}).catch(() => {});
    };
    // #14102: a caller proves that the new worker is another one by a global the old one held.
    const restartWorker = async () => {
      const workers = async () => (await send("Target.getTargets")).targetInfos
        .filter(x => x.type === "service_worker" && x.url.endsWith("/worker.js"));
      const [old] = await workers();
      // An attached session would keep the stopped worker's target, so both go together.
      await Promise.all([send("Target.closeTarget", {targetId:old.targetId}),
        send("Target.detachFromTarget", {sessionId}).catch(() => {})]);
      for (let i = 0; i < 100 && (await workers()).some(x => x.targetId === old.targetId); i++) await sleep(50);
      // The setup page asks for the status, which starts a stopped worker.
      await send("Target.createTarget", {url:old.url.replace(/worker\.js$/, "setup.html")});
      return runIn(await attachWorker(send));
    };
    return await body({run, openPage, press, shoot, restartWorker, url:`http://127.0.0.1:${server.address().port}/`});
  } catch (error) {
    failed = true;
    throw error;
  } finally {
    server.close();
    try {
      await closeBrowser(proc, work, limit);
    } catch (error) {
      // #14416: the test's own error, or its timeout, is what the runner reports; the cleanup error is printed.
      if (!failed && !t.signal.aborted) throw error;
      console.error(`${t.name}: the cleanup failed too: ${error.message}`);
    }
  }
}
