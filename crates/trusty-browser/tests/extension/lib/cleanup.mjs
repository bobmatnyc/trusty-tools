// #14416: ends the browser `withChromium` launched and removes its files.
// Why: Chromium's helper processes can outlive the browser process and still write its profile, so removing the
//   profile when the browser process exits can fail with ENOTEMPTY.
// What: `closeBrowser` removes the files only when none of the browser's processes is left, and throws naming
//   every process still there after the limit.
// Test: tests/extension/test_harness_cleanup.mjs.
import {execFileSync} from "node:child_process";
import {rmSync} from "node:fs";

// The browser's live processes: those in its process group, and any that left the group but names `work` in its
// arguments, as Chromium's helpers do through --user-data-dir. A finished process not yet reaped (state Z) can
// write nothing and does not count.
export function browserProcesses(pgid, work) {
  const out = execFileSync("ps", ["-A", "-ww", "-o", "pid=", "-o", "pgid=", "-o", "stat=", "-o", "args="],
    {encoding:"utf8", maxBuffer:1 << 26});
  return out.split("\n").map(line => /^\s*(\d+)\s+(\d+)\s+(\S+)\s+(.*)$/.exec(line))
    .filter(m => m && !m[3].startsWith("Z") && (Number(m[2]) === pgid || m[4].includes(work)))
    .map(m => ({pid:Number(m[1]), args:m[4]}));
}

// Waits up to `limit` ms for them all to go, calling `each` on every one still there; answers those left.
async function remaining(pgid, work, limit, each = () => {}) {
  for (const until = Date.now() + limit; ; await new Promise(done => setTimeout(done, 50))) {
    const left = browserProcesses(pgid, work);
    if (!left.length || Date.now() >= until) return left;
    left.forEach(each);
  }
}

// `proc` must have been spawned detached, so that its pid is its process group. The kill after the limit only
// keeps a leak from outliving the test: the close still fails, for a hung browser as for a helper.
export async function closeBrowser(proc, work, limit) {
  let leak = null;
  if (proc.pid) {
    proc.kill();
    const left = await remaining(proc.pid, work, limit);
    if (left.length) {
      leak = new Error(`browser processes still running ${limit} ms after the close:\n` +
        left.map(p => `  ${p.pid} ${p.args}`).join("\n"));
      const stuck = await remaining(proc.pid, work, 5000, ({pid}) => {
        try { process.kill(pid, "SIGKILL"); } catch (error) { if (error.code !== "ESRCH") throw error; }
      });
      if (stuck.length) {
        leak.message += `\nSIGKILL did not end ${stuck.map(p => p.pid).join(", ")}; ${work} is left in place`;
        throw leak;
      }
    }
  }
  try {
    rmSync(work, {recursive:true, force:true});
  } catch (error) {
    if (!leak) throw error;
    leak.message += `\nand ${error.message}`;
  }
  if (leak) throw leak;
}
