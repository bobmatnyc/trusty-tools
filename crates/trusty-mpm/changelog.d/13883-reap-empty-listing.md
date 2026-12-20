Fixed
- The daemon's 60 s reap tick no longer marks a live session stopped when tmux lists no session or a different server: it stops the record only when the record's own tmux server process is dead, or started before the last host boot. A session whose server really died is still marked stopped on the next tick (#13883).
