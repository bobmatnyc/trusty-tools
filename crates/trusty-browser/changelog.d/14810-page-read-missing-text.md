Fixed

- `page_read` with `include_text` returns the text of open shadow roots and same-origin frames, which it left out while the reply looked complete. Each part follows a `[within <path> #<n>]` line. The new optional field `text_omitted` counts what was not collected: `closed_shadow`, `hidden_frame` and `unreadable_frame`. Text of a scope or a frame that the page hides is no longer returned. Reload the extension to use it (#14810).
