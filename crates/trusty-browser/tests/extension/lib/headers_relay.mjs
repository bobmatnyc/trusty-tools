// The browser end of the live site check (#14102, #14196): a throwaway Chromium with the shipped extension, and
// two loopback origins that log the header each request carried.
// Why: `the_listed_site_gets_the_header_in_a_real_browser` (tests/parity_pages/headers_live.rs) runs the broker, which
//   talks to the extension through Chrome's native messaging; that needs an install in the user's own profile. This
//   program takes that one hop's place and hands each broker command to the extension's own command table.
// What: prints {"listed","unlisted"}, the two origins, then answers each line of stdin with one line:
//   {"command"} runs a broker command on the open tab; {"go"} loads that URL there and tells the header it carried.
//   Ends, and removes the browser and its profile, when stdin closes. A start over 55 s, or a line over 30 s (or the
//   milliseconds given as an argument), stops the browser and ends with exit code 1. That end takes up to 20 s
//   (SIGKILL after 5 s, then `closeBrowser`: 10 s and 5 s), so the Rust side waits 80 s for a line.
// Run: the Rust test starts it; under lib/, so `node --test tests/extension/*.mjs` does not.
// Test: `a browser that hangs is stopped, and the relay ends`.
import {createServer} from "node:http";
import {createInterface} from "node:readline";
import {fileURLToPath} from "node:url";
import {OPEN, sleep, withChromium} from "./chromium.mjs";

const FIXTURE = fileURLToPath(new URL("../fixtures/streamed_fallback.html", import.meta.url));
const NAME = "x-preview-identity";
const ASK = `async ask => { try { return await __qa.command(ask); } catch (error) { return __qa.failure(ask, error); } }`;
const GO = "async ({tab, url}) => { await chrome.tabs.update(tab, {url}); }";
const PRELUDE = `chrome.identity.getProfileUserInfo = async () => ({email:"qa@example.org"});`;

const say = value => process.stdout.write(JSON.stringify(value) + "\n");
const seen = new Map();
const serve = (req, res) => {
  seen.set(`http://${req.headers.host}${req.url}`, req.headers[NAME] ?? "none");
  res.writeHead(200, {"Content-Type":"text/html", "Cache-Control":"no-store"});
  res.end("<title>page</title><body>ready</body>");
};
const servers = [createServer(serve), createServer(serve)];
for (const server of servers) await new Promise(done => server.listen(0, "127.0.0.1", done));
const [listed, unlisted] = servers.map(s => `http://127.0.0.1:${s.address().port}`);
const LIMIT = Number(process.argv[2] ?? 30000);
const stop = new AbortController();
// Stopping the browser fails the command that waits for it, so withChromium cleans up and this program ends.
let timer;
const limit = (ms, what) => {
  clearTimeout(timer);
  timer = setTimeout(() => { console.error(`headers_relay: ${what} took over ${ms} ms`); stop.abort(); }, ms);
};
limit(55000, "the start");
try {
  await withChromium({name:"headers_relay", signal:stop.signal}, FIXTURE, async ({run}) => {
    const {tab} = await run(OPEN, listed + "/start");
    clearTimeout(timer);
    say({listed, unlisted});
    let turn = 0;
    for await (const line of createInterface({input:process.stdin})) {
      const {command, go} = JSON.parse(line);
      limit(LIMIT, command ? "a command" : "a load");
      if (command) say(await run(ASK, {...command, tab, email:"qa@example.org"}));
      else {
        const url = `${go}/turn${++turn}`;
        await run(GO, {tab, url});
        for (let i = 0; i < 100 && !seen.has(url); i++) await sleep(100);
        say({got:seen.get(url) ?? "never asked for"});
      }
      clearTimeout(timer);
    }
  }, {prelude:PRELUDE});
} finally {
  clearTimeout(timer);
  for (const server of servers) { server.closeAllConnections(); server.close(); }
}
