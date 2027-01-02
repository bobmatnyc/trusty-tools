Fixed

- `trusty-search start` no longer deletes settings from `daemon.env`. It
  used to rewrite the file with only the memory and tuning variables set in
  its environment, which dropped every other key, every comment and a
  `TRUSTY_DEVICE` line held only in the file. A start now updates just the
  keys it persists, keeps every other line as written, and replaces the file
  atomically. A `daemon.env` that exists but cannot be read, or cannot be
  written, now stops every start with an error that names the file and the
  cause, in the service log and in the `trusty-search start` output, instead
  of being overwritten or skipped with a warning. The same check runs
  before a command auto-starts the daemon and before `trusty-search restart`
  on Linux stops the running one, so a bad `daemon.env` returns its error to
  the caller and leaves the running daemon up. A first start with no
  `daemon.env` creates it (Refs #14541).
