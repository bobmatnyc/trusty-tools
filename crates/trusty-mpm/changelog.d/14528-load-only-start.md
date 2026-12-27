Changed

- A session start only loads the search index of its own project. It creates, rebuilds and reindexes nothing, and reports a missing, empty, stale or unavailable index with the command that fixes it (#14528).
- An index that a decommission parked is opened without a reindex when a session starts again, and its state no longer fails a spawn, a resume or an in-place reactivate (#14528).
