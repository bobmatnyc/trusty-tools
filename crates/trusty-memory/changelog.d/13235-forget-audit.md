Fixed

- Every drawer removal now writes an audit record that names its caller (`mcp`, `http`, `hook`, `health_probe`, `maintenance` or `library`) beside the drawer id, palace, time and reason, and `trusty-memory palace deletions <palace>` lists user forgets with a `caller=` field. When the record cannot be written, nothing is removed; see the entry for #14232. User-forget records hold no drawer content (Refs #13235).
