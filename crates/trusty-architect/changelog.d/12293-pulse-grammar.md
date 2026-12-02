Fixed
- The strict `Task:` pulse grammar is one matcher shared by the IL agent and the tasks port; a `pct:` written in non-ASCII digits now reads as its value, as Python's `int()` reads it, instead of 0 (#12293).
