Fixed
- The deferred-spool-file tests no longer read a stale lock inherited by a concurrent test's child process as a live holder; the deferred file is moved to a fresh inode after the start's replay releases it ([#12521](https://github.com/bobmatnyc/trusty-tools/issues/12521))
