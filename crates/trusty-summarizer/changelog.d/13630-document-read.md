Added

- `trusty-summarizer open FILE [--root DIR]... [--cached-only]`: one read call. At or under `[read] full_max_tokens` (default 15,000, one setting for every format) it returns the full text with no model call and no warm server; over it, the cached summary plus an outline with line ranges. `--cached-only` answers `not_ready` with the outline and queues one background build. A summary build that fails answers `form: outline` with the reason. With the backend's API key unset, any read answers `not_ready` with reason `no_api_key` and the outline, makes no model call and queues nothing. A real path outside every `--root` is refused (`outside_root`), symlinks included. `size` prints `full_max_tokens` and `fits` (#13630)
- `Reader::follow_up` (library, `followup` module): a second evidence lookup when the first cited passage lacks the answer. It scores 3-line windows by the question's rare key terms, skips the cited lines, and serves up to three windows with `tokens_est`, the retry's cost for the savings rows. No model call. It recovers three of the 2026-12-16 benchmark's four arm C misses (`tests/followup.rs`) (#13630)

Changed

- `tokens_est` counts word, number and punctuation pieces instead of characters / 4. Laid-out PDFs no longer read about 2x high and DOCX about 38% low; every one of the 19 benchmark documents is within 21% of the measured count (`examples/estimate_check.rs`) (#13630)
- The result cache key carries a cache-affecting version (`CACHE_SCHEMA` 7), not the crate version, so a release that changes no cache-affecting setting keeps its cache. Two simultaneous builds of one key make one model call (#13630)
- `hooks/route-documents` names `trusty-summarizer open` and takes the limit from `size`; a converted document is routed only when it is over the limit (#13630)

Fixed

- `size` no longer reads a file refused as `too_large` whole to hash it for the usage log (#13630)
