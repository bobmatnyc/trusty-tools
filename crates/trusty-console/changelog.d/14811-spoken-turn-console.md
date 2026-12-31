Security

- The ask route forwards `"spoken": true` at protocol 9, so a daemon that would ignore it refuses with a `502 protocol_mismatch` instead of granting anything; a non-boolean `spoken` is a `400` before any dial, and a typed ask keeps its bytes (Refs #14811). New `GET /api/console/assistants/{id}/status`, behind the owner guard of `/turns`, passes the daemon's `features` list through unchanged, or answers `running: false` and no features.
