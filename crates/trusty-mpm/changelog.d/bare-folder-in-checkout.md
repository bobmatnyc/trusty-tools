Fixed

- Commands that start a session judge the folder a path ends in: an empty path means the current folder, `absent/../folder` means `folder`, and a symlink that leads nowhere is refused
- A tmux session starts in a folder whose name contains `#` or ends in `;` as it is written; tmux changed such a name before
- `tm session start` without `--account` no longer fails at the account check in a bare repository; the check still runs
