Security

- `tmux kill-session -a`, which ends every other session, is refused wherever `kill-server` is: typed or in a script, also with `[pm_guard] enabled = false`. An `-a` before or after a `-t` value from a variable or a substitution is read too. Private test servers and, with the setting off, a kill of one named session stay allowed ([#14510](https://github.com/bobmatnyc/trusty-tools/issues/14510))
