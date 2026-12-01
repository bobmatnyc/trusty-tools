# trusty-websearch

Web search and page fetch as a library, ported from
[Belluxx/sharp-search](https://github.com/Belluxx/sharp-search) 1.1.1
(commit ba28252, MIT; notice in `LICENSE-sharp-search`). No daemon, socket
or MCP tool. Not published. Tracking issue: #12413.

## Status

Phase 1 (day-1 spike) only: one page fetch through
[primp](https://crates.io/crates/primp) 2.0.1 and an HTML-to-text pass. Search
back ends, the public-address guard and paging come in phase 2.

## What the fetch presents to sites

- First attempt: primp's Safari 26.4 on macOS profile (the TLS handshake,
  HTTP/2 settings and headers of that browser).
- Fallback user agents (the `fallback_bot_set` spike only, through a client
  with no impersonation): the Slackbot link expander and the iMessage
  link-preview string, both listed verbatim in `FALLBACK_AGENTS` in
  `src/fetch.rs`.

Sites can block any of these without notice.

## Spike

```bash
cargo test -p trusty-websearch --test bots_spike -- --ignored --nocapture safari_only_bot_set
```

Limits follow upstream: 30 s per fetch, 2 MB body, 5 redirects, 5 workers.
