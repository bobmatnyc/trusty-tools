Changed

- `tokens_est` counts word, number and punctuation pieces instead of characters / 4. Laid-out PDFs no longer read about 2x high and DOCX about 38% low; every one of the 19 benchmark documents is within 21% of the measured count (`examples/estimate_check.rs`) (#13630)
- The result cache key carries a cache-affecting version (`CACHE_SCHEMA` 7), not the crate version, so a release that changes no cache-affecting setting keeps its cache. Two simultaneous builds of one key make one model call (#13630)
- `hooks/route-documents` names `trusty-summarizer open` and takes the limit from `size`; a converted document is routed only when it is over the limit (#13630)
