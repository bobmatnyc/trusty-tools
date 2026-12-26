Added

- Trial, switched off by default: `TRUSTY_LEXICAL_ENGINE=tantivy` serves the word lane from Tantivy files in the data directory instead of the in-memory BM25 index. The same chunks match; their ranking is Tantivy's own. redb stays the source of truth: a missing, damaged or outdated word index is rebuilt from it. Unset or `memory` keeps the in-memory index and creates no files; any other value refuses the start. Index status and `search.health` report `lexical_engine` and `lexical_state`. (#14194)
