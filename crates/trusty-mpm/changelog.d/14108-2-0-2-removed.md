Removed

- support for the old `<project>/.base` layout has ended: tm no longer lists its worktrees or sweeps them up, and `tm doctor` in the project prints the steps to convert it; decommissioning a session in such a worktree, by hand or by the idle clean-up if that is on, still removes the worktree after the usual checks
