Fixed
- `ta plan add` with `--origin-thread` no longer makes a second plan when an active or paused plan from the same thread already has the same assistant, instruction, rule and zone; it returns that plan. Without a thread link, each add still makes a new plan (#13284).
