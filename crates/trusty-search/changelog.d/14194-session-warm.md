Added

- `trusty-search serve` asks the daemon once, at its start, to ready its pinned
  index in the background. `search.warm.start` takes an optional `index_ids`
  list (at most 2); the daemon adds the vector sibling of an index without
  vectors. Off by default: set `TRUSTY_SESSION_WARM=on` for the daemon,
  which refuses to start on any value but `on` or `off`.
  `search.warm.status` reports each id under `session` (Refs #14194).
