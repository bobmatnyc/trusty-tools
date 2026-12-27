Added

- `search_rpc::METHOD_PROJECT_OPEN` and `search_index::open_project_index` load a project's index without a create or a reindex, and report its state (#14528).
- The reindex trigger names itself to the daemon as `trusty-common` (#14528).
- `search_rpc::ensure_project_blocking` is removed; its one caller, the session launch, no longer creates an index (#14528).
