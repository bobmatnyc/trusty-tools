Security

- `trusty-memory-admin` now asks for operator presence (Touch ID, or the login password) before every verb, after the agent check. The prompt names the verb and its arguments. A declined, timed-out or unavailable check (over SSH, with no GUI session, or off macOS) refuses with exit code 77 and opens no store, writes no file and calls no daemon. This closes the detached-caller gap the agent check leaves. The integration tests answer the check through a seam that only a debug build with the test-only `admin-presence-fake` feature contains (Refs #14699, #14843).
