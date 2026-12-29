Fixed
- `ta plan add` without `--origin-thread` no longer makes a second plan when an active plan without a thread already has the same assistant, title, instruction, rule, zone and check; it returns that plan (#13284).
- A create that differs only in `--title` or `--monitor` now makes its own plan, with or without a thread.
- A create whose only equal plan is paused is now refused (exit 2) with that plan's id, with or without a thread. Before, a repeat from the same thread was reported as added and never ran.
