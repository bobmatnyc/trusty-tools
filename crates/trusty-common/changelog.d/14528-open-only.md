Added

- `search_rpc::METHOD_PROJECT_OPEN` and `search_index::open_project_index` load a project's index without a create or a reindex, and report its state (#14528). An index that is parked for any reason but a decommission is reported as `ProjectIndexState::Parked`, with the command that ends the park.
- The reindex trigger names itself to the daemon as `trusty-common` (#14528).
- `search_rpc::ensure_project_blocking` is removed; its one caller, the session launch, no longer creates an index (#14528).
