Fixed
- The deferred-spool-file tests no longer read a stale lock inherited by a concurrent test's child process as a live holder; the deferred file is moved to a fresh inode after the start's replay releases it ([#12521](https://github.com/bobmatnyc/trusty-tools/issues/12521))
- pm-guard regression tests pin that a script body's trailing comment holding `;` (`echo hi # it's; ./gone.sh`) runs nothing, and that a real `;`, a newline, a quoted or mid-word `#` and a here-string still refuse ([#12418](https://github.com/bobmatnyc/trusty-tools/issues/12418))
