Fixed
- `tm doctor`'s `worktrees` row no longer prints a bare "timed out" when the worktree inventory hits its deadline: it reports what the scan found so far ("at least K orphaned, N unscanned"), `Warn` when an orphan was already found and `Unknown` otherwise, never `Ok`. A complete scan reports as before ([#12500](https://github.com/bobmatnyc/trusty-tools/issues/12500))
