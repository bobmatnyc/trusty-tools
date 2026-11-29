Fixed
- `tm hook --pm-guard` refuses `git worktree remove` (with or without `--force`) and an `rm` of a checkout when a live tm session uses that directory as its root or a live tmux pane stands in it, for every caller including the PM, and names the session or pane; a census it cannot take refuses too (#12224).
- That rule judges every `git worktree remove` in a command, after `&&`, `;` or a `cd a || cd b` branch, and refuses a removal target it cannot resolve to a literal path (`"$w"`, `$(…)`) for every caller (#12224).
- The merged-PR worktree reclaim names a live tmux pane standing in a candidate before it falls back to the process check, and keeps the tree (#12224).
