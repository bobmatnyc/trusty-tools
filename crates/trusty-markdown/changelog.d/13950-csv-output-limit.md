Fixed

- A CSV with many short rows and one wide row no longer fills memory: rows are padded to the widest one, so 32 KB of input built a 384 MB table. The table's exact size is now computed before it is built, and one over `convert.max_output_bytes` (64 MiB by default) fails with `output_too_large` in the library, the CLI (exit 1) and the MCP server (`isError`). A CSV whose table is within the limit converts as before; `text::csv_table` takes the limit as a second argument (#13950)
