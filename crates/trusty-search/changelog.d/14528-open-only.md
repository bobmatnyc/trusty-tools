Added

- `search.project.open {root}` loads an unloaded or decommission-parked index and queues no reindex, embed, rebuild or watcher; a root with no index is refused as `project_not_indexed` (#14528).
- `search.project.open` leaves every other park alone and answers `index_parked` with the reason and the `project unpark` command (#14528).
- `search.index.reindex` takes an optional `caller` name. Each accepted reindex writes one log line with its caller and force flag; an unnamed request is logged as `unknown` (#14528).
- The pre-wake of active projects only loads their indexes. The file watcher and any owed repair start on the first real use (#14528). Search, grep, chunk pages, chat, call chains, similar, typeahead, graph and file reads all count as use; `graph/stats` and status reads do not. A first use that is cut off, or whose watcher cannot start, leaves the work for the next one.
- The log line of a corpus swap says "force" for no run; before, it said so for every run (#14528).
