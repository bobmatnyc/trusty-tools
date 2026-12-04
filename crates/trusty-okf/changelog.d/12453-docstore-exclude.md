Added
- `build::docstore::scan_excluding` walks a doc store with an exclude list of
  file or directory name globs
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). A
  matching directory is pruned without being entered; `ScanOutcome` gains
  `excluded_files` and `excluded_dirs`. A pattern holding a path separator is
  refused (`validate_excludes`). `scan` is unchanged: it is `scan_excluding`
  with no list.
