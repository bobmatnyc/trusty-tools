Fixed
- An assistant's document index that an older `ta` limited to `include_paths: ["notes"]` has that setting removed when the ask daemon or the Runner starts, and on a confirmed bind. Nothing else in the index settings changes, and `ta` starts no reindex. Any other `include_paths` value is kept and logged (#13766).
- A `ready` document index with 0 chunks over a folder that holds Markdown files now reads as not connected, with the reason that it needs a rebuild, and is logged at start (#13766).
- A document index that trusty-search holds on disk only, as it does after 24 hours without a search, is no longer reported as unregistered. A start loads it only when it may still carry the old setting (#13766).
- After installing this release, run the rebuild for each document index that reads as not connected, and for each index the start log names as cleared, one index at a time (#13766).
