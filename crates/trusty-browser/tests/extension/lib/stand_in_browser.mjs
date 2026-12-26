#!/usr/bin/env node
// #14416: a stand-in for Chromium, run through TRUSTY_CHROMIUM by test_harness_cleanup.mjs.
// Why: how the harness ends a browser and its helpers must be testable without a browser.
// What: answers the few CDP calls `withChromium` makes at start, launches one helper, and exits 0 on SIGTERM.
//   STAND_IN picks the case: `group` a helper in the browser's process group that writes the profile for 1 s
//   after the browser is gone; `escaped` the same helper in a session of its own, naming the profile in its
//   arguments; `stuck` a helper that never exits; `hang` a browser that ignores SIGTERM; `sealed` a profile that
//   cannot be deleted. STAND_IN_OUT receives `profile`, `pids` and `writer`. Every process ends itself after 60 s.
import {spawn} from "node:child_process";
import {appendFileSync, chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync, writeSync} from "node:fs";
import {Socket} from "node:net";
import {join} from "node:path";
import {fileURLToPath} from "node:url";

const {STAND_IN:mode, STAND_IN_OUT:out} = process.env;
setTimeout(() => process.exit(9), 60000);

function helper() {
  const profile = readFileSync(join(out, "profile"), "utf8");
  if (mode === "stuck") process.on("SIGTERM", () => {});
  const browser = process.ppid;
  let end = Infinity, written = 0;
  const step = () => {
    if (mode !== "stuck" && end === Infinity && process.ppid !== browser) end = Date.now() + 1000;
    try {
      if (mode !== "stuck") writeFileSync(join(profile, "Default", `f${written++}`), "x");
    } catch (error) {
      writeFileSync(join(out, "writer"), `the profile went away under the helper: ${error.code}`);
      process.exit(1);
    }
    if (Date.now() < end) return setTimeout(step, 1);
    writeFileSync(join(out, "writer"), "wrote to the end");
    process.exit(0);
  };
  step();
  appendFileSync(join(out, "pids"), `${process.pid}\n`);
}

function browser() {
  const profile = process.argv.find(a => a.startsWith("--user-data-dir=")).slice("--user-data-dir=".length);
  mkdirSync(join(profile, "Default"), {recursive:true});
  writeFileSync(join(out, "profile"), profile);
  process.on("SIGTERM", () => { if (mode !== "hang") process.exit(0); });
  const helps = ["group", "escaped", "stuck"].includes(mode);
  if (helps) {
    spawn(process.execPath, [fileURLToPath(import.meta.url), "--type=helper",
      ...(mode === "escaped" ? [`--user-data-dir=${profile}`] : [])], {stdio:"ignore", detached:mode === "escaped"}).unref();
  } else {
    appendFileSync(join(out, "pids"), `${process.pid}\n`);
  }
  if (mode === "sealed") {
    writeFileSync(join(profile, "Default", "kept"), "x");
    chmodSync(join(profile, "Default"), 0o500);
  }
  const answers = {
    // No worker until the helper runs, so no case starts without it.
    "Target.getTargets":() => ({targetInfos:!helps || existsSync(join(out, "pids"))
      ? [{type:"service_worker", url:"chrome-extension://x/worker.js", targetId:"w"}] : []}),
    "Target.attachToTarget":() => ({sessionId:"s"}),
    "Runtime.evaluate":() => ({result:{value:true}}),
  };
  let buffered = "";
  // A socket, not a file stream: a file read blocked on the pipe would keep process.exit from finishing.
  const input = new Socket({fd:3, readable:true, writable:false});
  input.on("data", chunk => {
    const messages = (buffered + chunk).split("\0");
    buffered = messages.pop();
    for (const {id, method} of messages.map(m => JSON.parse(m))) {
      writeSync(4, JSON.stringify({id, result:answers[method]()}) + "\0");
    }
  });
  input.on("end", () => { if (mode !== "hang") process.exit(0); });
}

if (process.argv.includes("--type=helper")) helper(); else browser();
