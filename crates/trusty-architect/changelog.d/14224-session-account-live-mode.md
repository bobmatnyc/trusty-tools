Added

- `trusty-architect-tasks dashboard-feed` and `board-feed` have a live mode that writes the `accounts` records and the `board` field of the `sessions` records where the Python scripts write them. It is off by default and on only while `TRUSTY_ARCHITECT_FEEDS_LIVE` is exactly `1`; otherwise both verbs still refuse a path outside the shadow folder (#14224).
  - `board-feed` makes no GitHub call while the cooldown stamp is in force, as the script does.
  - In live mode `board-feed` stops with exit 1 before any GitHub call when the board table is missing, does not load or lists no boards.
  - `dashboard-feed` restores a session name the registry cut at 23 characters from the live tmux sessions, as the script does.
