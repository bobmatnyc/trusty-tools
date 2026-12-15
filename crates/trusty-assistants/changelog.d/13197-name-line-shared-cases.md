Fixed
- The Rust thread-name rule now gives the same text and name as the chat server for all 29 shared cases in `tests/fixtures/name_lines.json` (#13197). An answer with no name line keeps its trailing newline, an empty `thread-name:` line names nothing, and the name comes back cleaned and capped at 80 characters, not as the raw line.
