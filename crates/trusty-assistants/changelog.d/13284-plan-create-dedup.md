Fixed
- `ta plan add` with `--origin-thread` no longer makes a second plan when an active or paused plan from the same thread already has the same assistant, instruction, rule and zone; it returns that plan (#13284). The title is not compared; change the instruction, schedule or zone, or delete the first, to add another.
