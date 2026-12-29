Changed

- A session start only loads the search index of its own project. It creates, rebuilds and reindexes nothing, and reports a missing, empty, stale or unavailable index with the command that fixes it (#14528).
- An index that a decommission parked is opened without a reindex when a session starts again, and its state no longer fails a spawn, a resume or an in-place reactivate (#14528). An index that opens too slowly is a warning on the answer too.
- The answer of a spawn, a resume or a reactivate through the daemon carries the problem of the session's own index, not only the daemon log (#14528).
- An index that an operator parked with `trusty-search project park` stays parked when a session starts. The session reports it with the command that ends the park (#14528).
- Known limit: a session that runs on trusty-code still asks for a refresh of its index when it starts (https://github.com/bobmatnyc/trusty-tools/issues/14530).
