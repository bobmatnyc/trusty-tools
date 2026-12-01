Fixed
- A sandbox daemon (`TRUSTY_SANDBOX=1` with its own `TMUX_TMPDIR`) now runs its dead-session sweep against its own tmux server, so a `Starting` session whose tmux session is gone is removed and no longer blocks a relaunch under its name. Outside a sandbox the sweep's gate is unchanged. The launch refusal for such a record no longer promises it is removed within a minute (#12209).
