Fixed
- `parity` now leaves repeating-reminder rows out of the alert and wake comparison on both sides and prints the count, because an ack moves the reminder's `at` forward and the shadow cannot see that it fired. A shadow-only row for a one-time reminder acked while still pending, which the live poller never fired, leaves as an ack race with one printed proof line per row (#13716).
