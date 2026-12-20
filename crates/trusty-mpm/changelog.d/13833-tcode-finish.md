Fixed

- A `tcode` run that finished with exit status 0 is no longer started again by the auto-resume sweep or by the boot reconcile ([#13833](https://github.com/bobmatnyc/trusty-tools/issues/13833)).
  - The `tcode` launch line now ends with the internal verb `tm __run-finished $?`, which records the stop cause `completed` in the session store. It writes the store directly, so it works with the daemon down.
  - A run that exits with any other status, or is cut off by a crash, a kill or a reboot before the verb runs, is resumed as before.
  - `tm session resume` still starts a finished session.
  - An older `tm` cannot read a store that holds a `completed` record. Do not run an older daemon against the store after a finished run.
