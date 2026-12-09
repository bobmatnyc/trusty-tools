Added

- Delphi / Object Pascal sources are indexed: `.pas`, `.dpr`, `.dpk`, `.inc`
  and text-form `.dfm`, in any extension case. A file with a UTF-16 byte-order
  mark is decoded as UTF-16; any other file that is not UTF-8 is decoded as
  Windows-1252, so search, `grep` and boot reconcile find it instead of
  skipping it. Only a binary `.dfm` form adds no chunks; a source file is
  never emptied. `.pas`, `.dpr`, `.dpk` and `.inc` count as source in
  code-mode filtering and ranking, and their filenames earn the exact-match
  floor in any case.
