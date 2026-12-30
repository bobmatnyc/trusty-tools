Added

- `memory_list` takes an optional boolean `hide_retired` (default `false`). When `true`, the list leaves out every drawer a later write to its Tier C slot retired (the drawer carries a `superseded-by` marker), applies the filter before `limit`, and the reply carries `hide_retired: true`. A daemon without the argument ignores it and omits that field, so the echo tells a caller the filter ran. Without the argument the list is unchanged and still shows retired drawers, which stay stored and readable by id (Refs #13432).
