Fixed
- A tmux session name holding a `.` is now targeted as `=<name>:`, so tmux 3.7 reaches that session instead of reading `=tm-x.y` as pane `y` of `tm-x`: the rc pane probe (rc restore and disconnect, fleet `--rc`, self-clear), `architect-start`'s running probe, `init`'s watch-set pane listing, and the cutover's supervisor `kill-session`. Other names keep the exact `=<name>` (#13643).
- The watchdog relauncher refuses a session name holding `:`, `.` or whitespace before any tmux call, with the same rule `poll_config` applies: tmux 3.7 cannot reach a `:` session once it exists (#13643).
