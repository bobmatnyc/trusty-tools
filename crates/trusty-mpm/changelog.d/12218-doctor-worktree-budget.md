Fixed
- `tm doctor` no longer runs past its budget on a checkout with many worktrees (#12218). The worktree inventory now runs beside the other checks with an 8 s bound, and its scan thread stops itself at that bound instead of running `git` per worktree after doctor gave up. When the bound is hit, the `worktrees` row reads timed out and every other check still runs.
