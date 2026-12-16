Added

- `GET /indexes?details=true` (`search.indexes.list`, `trusty-search list --details --json`) and `index_status` now carry `freshness` (`fresh`, `unwatched` for a resident index with no active watcher, `behind`, `never_indexed`, `root_missing`, `unknown`) and `duplicate_class` (`worktree`, `orphan`, `same_root`, `nested_root`, `content_twin`, or `null` for the ruling-f7 winner) on every index row, parked rows included. Freshness compares HEAD and the newest changed file with `last_indexed`; a failed git probe reads `unknown`, never `fresh`. No corpus is loaded (#10534).
