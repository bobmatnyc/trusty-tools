Fixed
- `tm hook --pm-guard` no longer refuses a `git commit` as one it "cannot place" (GP-019) when a quoted string in the same command holds a `(` and a here-document body holds an apostrophe. The apostrophe was read as an open quote, so the quoted `(` read as a subshell that never closes. A commit inside a real unclosed `(` is still refused (#12429).
