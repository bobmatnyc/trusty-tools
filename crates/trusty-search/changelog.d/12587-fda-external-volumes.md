Fixed

- Full Disk Access is named only for an index root on an external or network
  volume (refs [#12587](https://github.com/bobmatnyc/trusty-tools/issues/12587)).
  Registering such a root (`search.index.create`, the `create_index` MCP tool,
  `trusty-search index`) answers a one-line `fda_notice`, and the CLI prints it;
  a local root's answer carries none.
- The warm-boot "< 80% of prior" error no longer blames a revoked Full Disk
  Access grant or a changed cdhash. With no skipped root on an external volume
  it names no permission cause; the allowlist error no longer mentions Full
  Disk Access. A probe-skipped root on an external volume gets its own error
  line with the Full Disk Access notice, and a permission error on a local root
  during the colocated scan no longer names Full Disk Access.
- `/health` `warmboot_summary` gains `indexes_skipped_external`, the live count
  of probe-skipped roots on an external volume (a subset of
  `indexes_skipped_tcc`). `WarmBootSummary` gained that public field, and
  `ColdIndexStore` gained `probe_skipped_external_len`.
