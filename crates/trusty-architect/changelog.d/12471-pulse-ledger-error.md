Fixed
- `task-pulse run` stops its cursor and reports `error` when a per-ledger `state.json` cannot be read or parsed, for an IL tag and for a dashboard tag that names an IL task, instead of filing an orphan (or dropping the IL note) and moving past the line ([#12471](https://github.com/bobmatnyc/trusty-tools/issues/12471)).
