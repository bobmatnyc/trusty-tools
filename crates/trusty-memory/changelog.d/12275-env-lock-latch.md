Fixed
- After one test's 300 s wait on the crate's env lock times out, every later test that finds the lock still held panics at once, naming the stalled holder, instead of waiting its own 300 s. A stalled run now reports in minutes rather than outlasting the CI job (#12275).
