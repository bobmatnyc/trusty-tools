Added

- The daemon socket serves `memory.drawer_get {palace_id, drawer_id}`, which reads one drawer by id from the palace's durable store, so a drawer past `memory_list`'s page limit is still found. It answers `{palace_id, drawer_id, found, drawer}`: `found: false` means the palace opened and holds no such drawer, for example after a forget. An unparsable id (`-32602`), an absent palace (`-32004`) and any failure to read the palace or the row are errors, never `found: false`. It is not an MCP tool, so `tools/list` is unchanged (Refs #13438).
