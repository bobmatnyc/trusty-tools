Fixed

- Vector search on an index of at most 50,000 vectors now compares the query
  with every stored vector instead of walking the HNSW graph, so a file whose
  graph node is no longer reachable is still returned. Path-scoped vector
  search does the same. Scores keep the graph search's cosine scale. Larger
  indexes search the graph as before (Refs #14345).
