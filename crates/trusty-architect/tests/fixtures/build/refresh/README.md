# Build refresh-layer goldens (#12471 item a)

Synthetic inputs for `src/build/refresh/`, the port of `dashboard_build.py`'s
gh refresh pool (`fetch_all`, `gh_json`, the backoff and GraphQL budget, the
persisted `build-repos.json`, `live_repos`, `discover_repos`).

`record.py` writes `cases.json` (each case is a scripted gh, an optional seed
cache file and a list of steps) and runs every case on the frozen script with
gh (`subprocess.Popen`), the clock (`time.time`), tmux and git (the `run`
argument) and the cache directory (a temp dir) replaced. It writes
`expected.json`: per step, the `json.dumps` of the result and of the gh, tmux
and git calls made. Repos are `org-a/*` and `org-b/*`, the priority repo is
`org-a/alpha`, the gh config dirs are `<cfg-a>` and `<cfg-b>`, URLs use
`example.invalid`. The pool runs one worker so the cache file's repo order is
fixed.

Regenerate from this directory:

```sh
python3 -I record.py <architect checkout>/scripts
```

Test: `refresh_matches_python_goldens` in `src/build/refresh/tests.rs`.
