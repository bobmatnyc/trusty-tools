Fixed

- After a full index build, every stored vector is found by its own query
  again. A graph filled from empty left some vectors with no link a search
  could follow. The build now gets the graph width its size calls for, ends
  with a check of every vector, and re-links the ones it cannot find, without
  a second full graph in memory. A repair a restart interrupts runs at the
  next load. Vectors the repair cannot reach are logged with their count and
  the index path (Refs #14095).
- When a corrupt vector snapshot fails to open and the attempt empties the graph
  in memory, vector queries now fail with an error that names the forced
  reindex. They no longer answer with no results or hang (Refs #14338).
