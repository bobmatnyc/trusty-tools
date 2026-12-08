Added

- Delphi / Object Pascal sources are indexed: `.pas`, `.dpr`, `.dpk`, `.inc`
  and text-form `.dfm`, in any extension case. A file that is not UTF-8 is
  decoded as Windows-1252, so search and `grep` find it instead of skipping
  it. A binary `.dfm` form adds no chunks and no error. `.pas`, `.dpr`,
  `.dpk` and `.inc` count as source in code-mode filtering and ranking.
