Fixed
- `tm fleet relaunch` and plain `tm` now succeed right after a session's tmux session is killed from outside, instead of refusing for up to 60 s; `tm sessions stop` on a dead Architect reports it stopped instead of answering 409. A live session, or one tmux cannot answer for, still holds its name (#13708).
