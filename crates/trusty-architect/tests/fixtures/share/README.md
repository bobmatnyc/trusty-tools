# share_* parity goldens (W1b)

Goldens for the `share_requests.py` and `share_links.py` ports (`src/share/`).
`generate.py` imports the frozen Architect scripts read-only and runs them on
synthetic inputs only: placeholder project names, `example.invalid` URLs and
made-up page and doc ids. Temp paths are written as `<TMP>`.

| File | Read by | Holds |
|---|---|---|
| `requests_cases.json` | `tests/share_requests_parity.rs` | 19 CLI runs: argv, seeded queue and log, stdout, stderr, exit code, files left, queue and log bytes after |
| `normalise_cases.json` | `tests/share_normalise_parity.rs` | 60 `doc_sync.normalise_line` lines and 6 texts with their `blocks` and `content_hash` |
| `links_cases.json` | `tests/share_links_parity.rs` | 34 store operations: result or `LinkError` text, store bytes after, files left |
| `doc_sync_cases.json` | `tests/share_doc_sync_parity.rs` | 51 `doc_sync.py` runs (#12296 W3g): steps of argv or file edits, stdout, stderr or the traceback's last line, exit code, every file after; written by `generate_w3g.py` |
| `dashboard_share_cases.json` | `tests/share_dashboard_parity.rs` | 22 `/api/share` requests: method, query, body, guard result, status, reply body, every file after; written by `generate_w3g.py` |
| `regen_word_table.py` | writes `src/word_table.rs`, read by `pystr::is_word` | Python's `re` `\w` ranges (#12279); run with `python3 -B -I regen_word_table.py` |

Regenerate (Python 3.14, from this directory; `-B` keeps `__pycache__` out of
the Architect checkout):

```bash
python3 -I -B generate.py <architect checkout>/scripts .
```

`generate_w3g.py` takes the same two arguments and also pins `doc_sync`'s
clock and pandoc runner.

The generator pins `share_requests._now` to `2026-11-01T12:00:00Z` and the
tests pass the same instant to the port.
