Fixed

- A reindex no longer removes the stored chunks of files it could not see. An incremental reindex removes a file only when its deletion is proven or the index's settings exclude it; files under an unreadable folder, an absent index root, a link that does not resolve or an index root with no entry are kept, `last_walk_error` says why, and `last_indexed_at` is not stamped. To empty an index whose root is empty, remove it and register it again. A forced reindex that would lose such files is refused and names the location (#13873)
