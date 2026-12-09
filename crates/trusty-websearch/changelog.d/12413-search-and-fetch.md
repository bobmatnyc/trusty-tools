Added
- `search(query, limit)`: DuckDuckGo HTML, Yahoo and Google CSE queried at once with a 3 s limit each, merged into one ranking, with a snippet date where the snippet starts with one, and typed errors for an empty or all-failed search (#12413).
- `fetch(url, offset)`: the page as text in 40,000-character parts, with the Slack and iMessage-preview fallbacks after a refusal and a guard that refuses non-public addresses on every redirect hop (#12413).
- `search_with(query, SearchOptions)`: an engine that timed out is skipped for 60 s and one that refused for 600 s, held in process memory only; `skip_failed_engines: false` turns the skip off (#12413).
- A test-only `websearch` example CLI and a 24-query network test (#12413).
