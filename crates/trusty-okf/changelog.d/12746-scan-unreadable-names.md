Added
- `build::docstore::ScanOutcome` gains `unreadable: Vec<UnreadableFile>`: each
  file the walk could not read, by its path relative to the scanned root and a
  reason kind (`too_large`, `permission_denied`, `io_error`). The free-text
  `errors` list is unchanged ([#12746](https://github.com/bobmatnyc/trusty-tools/issues/12746)).
