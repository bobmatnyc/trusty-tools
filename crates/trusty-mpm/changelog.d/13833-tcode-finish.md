Fixed

- A live plain `tcode` session is no longer marked `errored` after launch or resume because no `claude` process runs in its pane ([#13833](https://github.com/bobmatnyc/trusty-tools/issues/13833)). The launch check now looks for the `tcode` process. A `tcode` run that finished with status 0 before the check saw it also counts as started.
- A plain `tcode` run that ended by itself, cleanly (status 0) or with status 3, 5 or 6, is recorded as ended and is no longer started again by the auto-resume sweep or by the boot reconcile ([#13833](https://github.com/bobmatnyc/trusty-tools/issues/13833)).
  - Status 5 is the deadline and 6 the turn cap. Status 3 has four causes: the agent loop or a model call errored, the run was cancelled, a setting was rejected before the run started, or `tcode`'s own `serve --stdio` child died.
  - The plain `tcode` launch line now ends with `; tm __run-finished "$?"` (`$status` in a fish pane), which hands the exit status to the internal verb. The verb records the stop cause `completed` for status 0 and `ended_in_error` for 3, 5 and 6 in the session store. It writes the store directly, so it works with the daemon down.
  - A run that is cut off by a crash, a kill, a reboot or a lost tmux server, or that exits with any other status, is resumed as before.
  - `tm session ls` marks a run that ended in error `[resume-parked]`, and its JSON gives the reason in `auto_resume_parked`, so it does not read as a clean finish.
  - The `tcode-micro` launch line reports only a clean finish, and its exit marker still prints the status of `tcode`.
  - A pane rebind that marks an ended run active again keeps its stop cause.
  - `tm session resume` still starts an ended session.
  - The store writes a finished run as `"stop_cause":"deliberate"` with `"stop_completed":true`, and one that ended in error with `"stop_ended_in_error":true`. An older `tm` loads the store and reads either run as deliberately stopped, so it does not run it again.
