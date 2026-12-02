Added

- `build::refresh`: the Build view gh refresh pool, ported from the Architect `dashboard_build.py` (#12471 item a). `RefreshPool::fetch_all` serves cached repo rows at once and refreshes expired repos in the background with the script TTLs, rate-limit backoff, GraphQL budget and persisted `build-repos.json`; `live_repos`, `discover_repos` and `build_with_refresh` complete the seam to `build_json`. gh, tmux, git, the clock and the cache directory are injected; a failed cache write is reported by `persist_status`. No command is added.
