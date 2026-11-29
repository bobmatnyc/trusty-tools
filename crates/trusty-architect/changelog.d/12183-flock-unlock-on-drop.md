Fixed

- The ledger and dashboard store locks now release with an explicit `flock(LOCK_UN)` when dropped. Before, a child process spawned by another thread while the lock was held inherited a copy of the lock descriptor, so the lock stayed held until that child started its program, and a concurrent writer could find it busy (Refs [#12183](https://github.com/bobmatnyc/trusty-tools/issues/12183))
