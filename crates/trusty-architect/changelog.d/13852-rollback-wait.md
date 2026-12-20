Fixed
- `rollback` waits for the configured `poll.timeout_s` plus 30 s for a running cycle, not a fixed 150 s, so it no longer gives up and leaves no poller while a permitted cycle still runs (#13852).
- When the config cannot be read, or is not the one the scheduler last ran with, `rollback` fails after 2 s with one alert and leaves the mode unchanged while a poller holds the poll lock; with the lock free it goes on and names the fault (#13852).
- The poll cycle gets `RUNTIME_SELFTEST` and `TMPDIR` when the scheduler has them (#13852).
