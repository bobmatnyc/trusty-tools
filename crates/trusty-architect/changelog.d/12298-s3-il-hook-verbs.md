Added
- `il::dispatch`, the port of `datg.py check-dispatch` (`dispatch_mode`, `task_mode`, `task_problem`, `check_dispatch`) with Python's decision, `DATG:` message, verb line and exit code, and the exception a malformed state entry raises (#12298). The golden in `tests/fixtures/dispatch/` is recorded from the Architect scripts at freeze `2b2096bf06` and replayed by `tests/dispatch_parity.rs`. Library only: `trusty-architect-il check-dispatch` still refuses.
- `tasks::track::tag::find_task_specs`, `task_tag.find_tasks` with each token's kind and `@MMDD` stamp (#12298).
