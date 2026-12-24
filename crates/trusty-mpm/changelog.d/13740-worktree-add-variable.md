Fixed
- A Bash `git worktree add` whose path only the shell knows (`"$VAR/x"`, `$(cmd)`, a backtick, `~`) is skipped with a plain, self-clearing record instead of setting the sticky ingest-failure marker, and is never recorded under a literal or cut-short path; a real ingest failure still sets the marker ([#13740](https://github.com/bobmatnyc/trusty-tools/issues/13740))
