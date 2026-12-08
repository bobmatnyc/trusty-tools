Added

- `browser_close_orphans` closes the orphaned tabs of the caller's own profile in one call and reports `closed` and `skipped` tabs; a leased tab is never closed, and an orphan leaves the list only on a confirmed close ([#12977](https://github.com/bobmatnyc/trusty-tools/issues/12977))
