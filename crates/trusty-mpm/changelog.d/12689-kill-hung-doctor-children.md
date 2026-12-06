Fixed
- `tm doctor` now kills a `gh`, `git` or `tmux` child that outlives its budget instead of leaving it running: the `gh_account` row's `gh auth status`, the `tmux_options` row's `show-options` reads and the `worktree_disk` survey's `git` calls are killed and reaped, and each such row reads `Unknown` rather than `Warn` or a clean "no worktrees" (#12689).
- `git remote get-url origin` behind the session-ref identity check is bounded; a hung `git` is an error the check refuses on, not a wait (#12689).
