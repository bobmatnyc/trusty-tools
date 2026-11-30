Added
- `trusty-architect-rc` ports `rc-restore.sh`, `rc-disconnect.sh` and `rc_urls.py` (with the `rc-lib.sh` steps) as `restore <session>...`, `disconnect <session>` and `url <session>`, with the scripts' stdout lines, exit codes and `relaunch.log` lines; a tmux call that cannot run, or a log that cannot be opened, fails closed (#12281)
