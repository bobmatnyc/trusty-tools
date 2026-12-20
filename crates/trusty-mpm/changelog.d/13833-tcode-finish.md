Fixed

- A live plain `tcode` session is no longer marked `errored` after launch or resume because no `claude` process runs in its pane ([#13833](https://github.com/bobmatnyc/trusty-tools/issues/13833)). The launch check now looks for the `tcode` process. A `tcode` run that finished with status 0 before the check saw it also counts as started.
- A `tcode` run that finished with exit status 0 is no longer started again by the auto-resume sweep or by the boot reconcile ([#13833](https://github.com/bobmatnyc/trusty-tools/issues/13833)).
  - The `tcode` launch line now ends with `&& tm __run-finished 0`, so the internal verb runs only when `tcode` exits 0. The line parses the same in sh, bash, zsh and fish. The verb records the stop cause `completed` in the session store. It writes the store directly, so it works with the daemon down.
  - A run that exits with any other status, or is cut off by a crash, a kill or a reboot before the verb runs, is resumed as before.
  - A pane rebind that marks a finished run active again keeps `completed`.
  - `tm session resume` still starts a finished session.
  - The store writes a finished run as `"stop_cause":"deliberate"` with `"stop_completed":true`. An older `tm` loads the store and reads the run as deliberately stopped, so it does not run it again.
