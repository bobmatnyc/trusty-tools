Changed

- `tcode tui` with no mode flag now runs in manager mode: the top-level PM delegates implementation work to a sub-agent. Pass `--no-delegate` for the solo agent that reads and edits files itself; `--delegate` is still accepted (#12780).
