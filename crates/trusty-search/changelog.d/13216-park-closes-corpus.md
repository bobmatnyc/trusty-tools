Fixed

- A residency park now closes the index's redb corpus before it reports
  success. It takes the store out of the indexer and waits up to 3 s for the
  last reference to drop; if a holder keeps it longer, the park rolls back and
  the index stays resident. Before, a park after a staged-swap force reindex
  could leave `index.redb` open, so every reload failed with
  `DatabaseAlreadyOpen` and queries answered `503 index_loading` until a
  restart (Refs #13216).
