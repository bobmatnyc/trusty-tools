Fixed
- `ta plan add` with `--origin-thread` no longer makes a second plan when an active plan from the same thread already has the same assistant, title, instruction, rule and zone; it returns that plan (#13284).
