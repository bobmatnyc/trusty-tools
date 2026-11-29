Fixed

- The post-rebuild re-link sweep stops once a pass leaves no fewer stranded
  vectors than the pass before, instead of removing and re-adding the same
  keys for every remaining pass. It logs one warning naming the index `path`
  and the count `left`, and the sweep line gains `plateau=` (Refs #11891).
