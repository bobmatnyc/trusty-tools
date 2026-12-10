Fixed

- A degraded trusty-search is reported as "Full Disk Access was denied" only
  for the indexes trusty-search reports skipped on an external volume
  (`indexes_skipped_external`); other probe skips are reported as skipped
  because their volume did not answer (refs
  [#12587](https://github.com/bobmatnyc/trusty-tools/issues/12587)). Against an
  older trusty-search that sends no external count, no skip names Full Disk
  Access. `WarmBootSummary` gained the public field `indexes_skipped_external`;
  struct literals that end in `..Default::default()` keep compiling.
