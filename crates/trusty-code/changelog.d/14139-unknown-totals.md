Fixed

- A run's token and cost totals are now unknown in every mode when a model call left them open: a call the deadline cut off, including a delegated coder's call, and a failed call that may have been charged, also when a retry then answered. Before, a normal-mode run reported such totals as known. A cache count of 0 on a counted call is now unknown in the per-call events and in the `run-task --json` cache totals, because the shared usage type stores a missing count as 0.
