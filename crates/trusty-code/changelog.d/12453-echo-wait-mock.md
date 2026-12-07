Added

- `TCODE_MOCK_LLM=echo-wait`: a mock that waits about 10 s in 2 s slices, then gives the `echo` answer. Each slice ends at a turn boundary, so a `ta ask` cancelled mid-wait stops within one slice and records no answer. For live cancel checks (#12453).
