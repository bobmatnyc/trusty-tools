Added

- `trusty-search serve` asks the daemon once, at its start, to ready its pinned
  index in the background. `search.warm.start` takes an optional `index_ids`
  list (at most 2); the daemon adds the vector sibling of an index without
  vectors. Off by default: set `TRUSTY_SESSION_WARM=on` for the daemon,
  which refuses to start on any value but `on` or `off`.
  An index in use keeps its place while a warmed one can give way instead;
  otherwise a warm holds the resident cap back for one sweep at most.
  With `TRUSTY_LEXICAL_ENGINE=tantivy` a warm also waits for the word index.
  A restore during a warm may start the same embedding backfill as a first
  search. `search.warm.status` reports each id under `session` (Refs #14194).
