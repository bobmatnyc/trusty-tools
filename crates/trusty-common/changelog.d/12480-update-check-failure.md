Added
- `lookup_crates_io` and `LookupError` in `trusty_common::update` answer `Err` when the crates.io lookup fails, so a caller can tell a failed lookup from "no newer version"; `check_crates_io` now logs the failure at `info` before mapping it to `None` (#12480).
