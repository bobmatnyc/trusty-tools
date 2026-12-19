Fixed

- `tctl install` and `tctl ensure` run outside a project folder no longer exit 2 on `palace-create`. The `index-register` and `palace-create` stages are skipped there, print `skipped, no project folder` with the command to run inside a project, and carry a `skipped` field in `--json`. The last line of `tctl install` names the skipped stages instead of saying `VERIFIED`. Every other ensure or health failure still exits 2, including a project-folder check that cannot be completed (#13727).
