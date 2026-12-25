Added

- `engine::retrieval::exact_lookup_configured` says whether `TRUSTY_MEMORY_EXACT_LOOKUP` turns exact lookup on in this process, so a program that opens a palace itself decides as the daemon does (Refs #14232).
- `memory.health` reports `embedder`, the model and precision that are loaded (`null` while none is), and `text_index`, whose state is `off`. Reading them loads no model. `trusty-memory doctor` has a "recall state" row with both, taken from the running daemon, and warns when an open palace has memories that could not be read (Refs #14232).
