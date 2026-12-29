Fixed

- A session warm loads an index without starting repairs; the first use starts them (#14528).
- A session warm no longer reports an index ready after a park took its corpus (#14528).
- A delete with data stops the word index first, and answers `data_deleted: false` when its files may remain (#14194).
