Fixed

- After a full index build, every stored vector is found by its own query
  again. A graph filled from empty left some vectors with no link a search
  could follow: 1,106 of 150,000 in one measured build. The build now gets the
  graph width its size calls for, ends with a check of every vector, and
  re-links the ones it cannot find, without a second full graph in memory. A
  repair a restart interrupts runs at the next load. Vectors the repair cannot
  reach are logged with their count and the index path (Refs #14095).
