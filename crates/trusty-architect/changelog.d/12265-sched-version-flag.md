Added
- `trusty-architect-sched --version` (or `-V`) prints `trusty-architect-sched <version>` and exits 0, so `tctl install` can health-gate the scheduler it places and read an installed build's version. A `--version` next to a verb is still a usage error (Refs [#12265](https://github.com/bobmatnyc/trusty-tools/issues/12265))
