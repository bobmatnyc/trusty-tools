Fixed

- An unreadable nested project instruction file such as `<project>/.claude/CLAUDE.md` now adds a `context_warnings` entry ("could not read <path>: <error>") and a note in the context, so it reaches the run report and the session event stream; before, it left only a log line. A file named by `claudeMdExcludes` still warns nothing (#12707).
