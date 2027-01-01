Fixed

- The runtime self-test no longer reports a healthy child as "check crashed: ... ended, but its output was still held open" when a process outside the child's group holds its output for over a second. The wait for that output now lasts until the child's own time limit, and at least one second; the handoff proof verifier gets the same wait (#14595).
