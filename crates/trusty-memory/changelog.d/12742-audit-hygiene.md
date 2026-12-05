Added
- `trusty-memory audit hygiene [--palace ID] [--json]` counts stale and duplicate drawers per palace, with rates, for the memory checkup. Stale means expired (`expires_at` passed) or superseded by another drawer of the palace; duplicate means an extra drawer with the same normalized-content hash. It reads a private copy of each palace store, writes nothing, and prints counts only (#12742).
