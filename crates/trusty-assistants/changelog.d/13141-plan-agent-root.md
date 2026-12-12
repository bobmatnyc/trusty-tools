Fixed

- `ta plan install-agent` (and `ta runner install-agent`) now writes the
  `TA_ASSISTANTS_DIR` the live ask agents' plists set, so the plan runner reads
  the plan stores the ask daemons and the console use. A `TA_ASSISTANTS_DIR` in
  the installer's environment that differs from theirs, or ask agents that
  disagree, is refused with exit 2 and writes nothing
  ([#13141](https://github.com/bobmatnyc/trusty-tools/issues/13141)).
