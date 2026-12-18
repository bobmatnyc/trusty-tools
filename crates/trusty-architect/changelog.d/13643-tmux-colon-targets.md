Fixed
- The questions tmux calls spell an `ARCH_Q_SESSION` name holding `:` or `.` with `_`, for `has-session`, `capture-pane` and `new-session` alike, so the stored name and the `-t` target match on tmux 3.6 and 3.7 ([#13643](https://github.com/bobmatnyc/trusty-tools/issues/13643))
- The poller renames a `tm-*` window by its `@N` window id instead of `=S:IDX`; tmux 3.7 keeps a `:` in a session name and splits the old target at it. `plan_window_renames` now returns the window id as a fourth field ([#13643](https://github.com/bobmatnyc/trusty-tools/issues/13643))
