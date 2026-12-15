Fixed
- On macOS, tm now identifies a `claude` process by its executable name, not by any `.claude` directory in its path. A `tm` built under `.claude/worktrees/` is no longer taken for `claude`, so `tm fleet relaunch`, the restart stop path and the orphan sweep do not signal it ([#13363](https://github.com/bobmatnyc/trusty-tools/issues/13363))
