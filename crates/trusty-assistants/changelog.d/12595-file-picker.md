Added
- The chat prototype composer has an "Attach from documents" folder icon that opens a read-only file picker over the folders given with the repeatable `--doc-root PATH` flag; picked files attach like an upload (5 MB cap), and any path outside its root, including `..` and symlink escapes, is refused.
