Fixed

- `trusty-search start` no longer deletes settings from `daemon.env`. It
  used to rewrite the file with only the memory and tuning variables set in
  its environment, which dropped every other key, every comment and a
  `TRUSTY_DEVICE` line held only in the file. A start now updates just the
  keys it persists, keeps every other line as written, and replaces the file
  atomically. A `daemon.env` that exists but cannot be read, or cannot be
  written, now stops the start with an error instead of being overwritten or
  skipped with a warning (Refs #14541).
