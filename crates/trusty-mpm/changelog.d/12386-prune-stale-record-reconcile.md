Fixed
- `prune-worktrees` no longer repeats the "#1845 F3" canonicalize warning on every sweep for a stopped or errored session whose workspace directory was deleted. It logs the session once at info as reconciled and keeps the raw path protected. A live session with a missing path, and any other canonicalize error, still warn on every sweep, and the warning now names the session ID (#12386).
