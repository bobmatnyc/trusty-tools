Fixed
- `trusty-architect-sched parity`: the poller-only arm of the `pm_message` ack-race rule read the live triage's held rows, which never hold a row the live side raised, so it always counted 0. It now reads the shadow side: the earliest ack or reply came 0-120 s after the live row and no later than the next shadow cycle start, so that cycle read the message after the ack (#13234).
