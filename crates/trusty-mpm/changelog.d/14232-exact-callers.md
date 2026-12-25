Fixed

- `tm memory recall`, `recall-deep` and `recall-all` end with the daemon's sentence about the issue numbers and names in the question, or about a search that did not check everything. `--json` already carried it. With exact lookup off the output does not change (Refs #14232).
- With exact lookup on, the memory block of a Session Manager chat turn and of a delegation ends with the sentence about the issue numbers and names in the message. A recall that failed is one line in the block, "Memory search did not answer this turn.", instead of nothing. A session palace that did not open when the daemon started gives the same line. `tm` reads `TRUSTY_MEMORY_EXACT_LOOKUP` in its own process. With it off the block does not change (Refs #14232).
- The recall of the `tm manager` portfolio palace returns what the exact lookup checked together with the hits. Nothing calls it yet (Refs #14232).
