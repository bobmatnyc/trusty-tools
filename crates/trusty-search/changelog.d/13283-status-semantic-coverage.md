Fixed

- `trusty-search status <index>` (and `index-status`, including the `--watch`
  line) prints semantic coverage from `semantic_coverage.vectors_present`
  over the chunk count. After a daemon restart a fully embedded index read
  `0/23,589 chunks  (0%)` because the line used the per-boot embed count; it
  now reads `23,589/23,589 chunks  (100%)  (0 embedded since start)`
  (Refs #13283).
