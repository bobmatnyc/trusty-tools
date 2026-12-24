Fixed

- `serve` now bounds its launchd stderr log, `service.stderr.log`, which had no rotation and grew to 133 MB. Past 16 MiB, checked every 10 s and once at start, the log rotates to `.1` and `.2` (two generations) and stderr reopens onto a fresh file. The first rotation moves an existing oversized log to `.1` intact. A failed rotation is written to stderr once and retried; it never stops the broker. A tty, pipe or foreground stderr is left alone (#13767).
