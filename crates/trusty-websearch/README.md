# trusty-websearch

A library for web search and page fetch, ported from Belluxx/sharp-search; it runs no daemon.

Nothing to configure here. Setup of the tools that use it goes through the Architect: run the installer, then `tm architect`.

Web search and page fetch as a Rust library, ported from
Belluxx/sharp-search 1.1.1 on GitHub
(commit ba28252, MIT). The upstream copyright and permission notice is kept in
`LICENSE-sharp-search`. The library runs no daemon and opens no listening socket.
Tracking issue: #12413.

```rust
let results = trusty_websearch::search("rust tokio spawn_blocking", Some(8)).await?;
let part = trusty_websearch::fetch(url, 0).await?;
```

- `search(query, limit)` returns up to `limit` results (default 8, at most
  20): rank, title, URL, a snippet of at most 500 characters, the engines that
  returned it, and a date when the snippet starts with one (`Nov 22, 2026 · `
  or `5 hours ago · `). An empty query, a search where every engine failed,
  and a search with no results are typed errors (`SearchError`).
  `search_report` also lists the engines that failed.
- `fetch(url, offset)` returns the page title and text in 40,000-character
  parts. The first part starts with the title and URL; a part with more text
  after it ends with `[Characters a-b of n. Use offset=b to continue]`. Pages
  are not cached: a call with an offset fetches the page again.

## What it sends, and to whom

Every site, identity and limit is listed in `src/config.rs`.

Search scrapes three services, each queried with the search text only:

- DuckDuckGo's HTML results page (`html.duckduckgo.com`).
- Yahoo's web results page (`search.yahoo.com`).
- Google Programmable Search (`cse.google.com`), with no API key. It uses the
  public search-box identifier of the blackle.com site,
  `partner-pub-8993703457585266:4862972284`. That identifier belongs to a
  third party; it is borrowed, not issued to this project.

`search_with_brave` also asks the Brave Search API (`api.search.brave.com`)
when the caller passes a `Brave` built from its own paid key. The key goes
only in the `X-Subscription-Token` header, through a plain client with no
browser profile and no redirects. The crate never reads a key from the
environment or a store. Brave's results rank first; a Brave failure is listed
with the other failed engines and the keyless results still return.

Fetch requests the URL the caller gives, and its redirects, and nothing else.
Before every request it resolves the host and refuses it when any address is
not public (loopback, private, link-local, shared, reserved, multicast,
including IPv4-mapped and NAT64 forms), then connects only to the addresses
it checked.

Identities presented:

- Search requests and the first fetch attempt use primp's Safari 26.4 on
  macOS profile: the TLS handshake, HTTP/2 settings and headers of that
  browser.
- When a site refuses the Safari attempt (HTTP 202, 401, 403, 405 or 429, or
  an Anubis or Akamai check page) or returns a near-empty scripted page, fetch
  retries with these User-Agent strings, through a client with no
  impersonation:
  - Slack's link expander: `Slackbot-LinkExpanding 1.0 (+https://api.slack.com/robots)`
  - iMessage's link preview: `Mozilla/5.0 (Macintosh; Intel Mac OS X 10_11_1) AppleWebKit/601.2.4 (KHTML, like Gecko) Version/9.0.1 Safari/601.2.4 facebookexternalhit/1.1 Facebot Twitterbot/1.0`
- When both agents fail too, fetch tries primp's Chrome 153 on macOS profile
  once. Upstream has no such step: some Cloudflare sites refuse primp's
  Safari handshake but serve its Chrome one (#12413).

Any of these services can block this traffic, change its page format, or
revoke the borrowed identifier without notice. Search then returns fewer
results or a typed error; fetch returns the refusal as an error.

## Limits

| Limit | Value |
|---|---|
| Results per search | 8 by default, 20 at most |
| Time per engine | 3 s; a refusal skips the engine for 10 minutes, a timeout for 1 minute |
| Fetch deadline | 30 s for the whole fetch, fallbacks included |
| Body read | 2 MB |
| Redirects | 5, each re-checked by the address guard |
| Page part | 40,000 characters |

## Tests

```bash
cargo test -p trusty-websearch --no-fail-fast
cargo test -p trusty-websearch --test queries -- --ignored --nocapture
cargo test -p trusty-websearch --test bots_spike -- --ignored --nocapture fallback_bot_set
```

The two ignored tests use the network: the 24 queries of the port's test
report, and upstream's 61-page bot-protection set. Their results depend on
the network's IP address.

Test-only CLI:

```bash
cargo run -p trusty-websearch --example websearch -- search "jaguar speed" 5
cargo run -p trusty-websearch --example websearch -- fetch <url> [offset]
```
