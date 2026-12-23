Fixed
- A corpus open that times out while redb flushes the header of an uncleanly stopped file, before redb reports its repair, now says a repair may be pending instead of the ordinary "an opener is still running" message. The open still times out at `TRUSTY_CORPUS_OPEN_TIMEOUT_SECS`, so a hung volume is still released (#12884).
