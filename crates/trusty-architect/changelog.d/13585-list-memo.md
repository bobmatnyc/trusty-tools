Performance
- `GET /api/items` (and every `GET /api/<coll>`) answers from a list memo instead of parsing every item file per poll: the port of the prototype's `ListMemo` (2 s settle window, 30 s max age, one background re-scan, dropped on each store write) with a per-file parse cache keyed on mtime, size and inode (#13585).
