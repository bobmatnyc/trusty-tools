Added

- `trusty-architect-sched` has a daily merge-to-check job, off by default. With `merge_check.mode` set to `on` in `registry.json` it adds one ledger task per open `status:merged` issue, keeps it until each acceptance criterion has closing evidence, and raises one list alert a day. `report` prints what a run would do and writes nothing. The job never writes to GitHub (#14154).
