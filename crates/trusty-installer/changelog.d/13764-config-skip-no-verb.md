Fixed

- Bare `tctl config` no longer exits 2 because a member has no `config --json` verb. Such a member prints `skipped` and is listed under `skipped` in `--json`. A member that crashes, times out, cannot start, prints invalid JSON or exits non-zero for any other reason is still `FAILED` and still makes the command exit 2. Naming only members without the verb exits 3 (#13764).
