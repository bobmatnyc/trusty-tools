Added
- Chat prototype: the header's More menu has an "Artifacts" entry, shown once a `--doc-root` is configured, that opens the existing `/docs` block editor. `/docs` with no document named now opens the Open picker at the first root's top level, listing its folders and `.md` files; a pick renders the file and a block save writes that file in place under the existing path guards (#12453).
