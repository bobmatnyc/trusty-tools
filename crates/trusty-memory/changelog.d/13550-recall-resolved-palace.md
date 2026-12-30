Added

- `memory_recall` and `memory_recall_deep` responses now carry `resolved_palace`, the canonical id of the palace searched after alias resolution. It is the `palace_id` the searched palace's own hits carry. `palace` still echoes the name the caller sent (Refs #13550).
