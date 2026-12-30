Fixed
- `ta plan` records a run as `done` when the assistant finished it but the reply never reached the tick: the 150 s limit expired, the daemon went away, or the tick was killed. It reads the assistant's own thread file, so the turn does not run a second time. An open, failed or unreadable turn is still recorded as `failed` (#13876).
