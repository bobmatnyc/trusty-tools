Fixed

- `tctl install` now names every missing prerequisite in one refusal and exits 3. With python3 and tmux both missing it lists both, each with its fix, instead of stopping at python3 and showing tmux only on the next run. A tmux gap and a git gap after the prerequisite phase are combined the same way. A single missing prerequisite keeps its old message (#14038).
