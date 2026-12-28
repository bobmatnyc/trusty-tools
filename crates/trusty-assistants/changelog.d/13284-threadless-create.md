Fixed
- `ta plan add` without `--origin-thread` no longer makes a second plan when an active or paused plan without a thread already has the same assistant, instruction, rule, zone and check; it returns that plan (#13284).
- A create that differs only in `--monitor` now makes its own plan, with or without a thread.
