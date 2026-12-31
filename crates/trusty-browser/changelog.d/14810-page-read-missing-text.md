Fixed

- `page_read` with `include_text` returns the text of open shadow roots and same-origin frames, which it left out while the reply looked complete. Each part follows a `[within <path> #<n>]` line. The new optional field `text_omitted` counts what was not collected: `closed_shadow`, `hidden_frame`, `unplaced_frame` and `unreadable_frame`. Text of a scope or a frame that the page hides is no longer returned, nor SVG definitions that are never drawn (#14810, #14812).
- `page_read` starts each marker line, `[frame <id>]` included, with a random value that the reply names as `text_marker`, so page text cannot pass for a marker. A secret field's content is removed wherever its root repeats it, and a short one no longer breaks up a longer one. Reload the extension to use it (#14812).
