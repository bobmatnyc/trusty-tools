Fixed

- A SIGTERM sent to a launchd standby right after it installs its stop handling
  no longer kills it with the default signal action. The handlers are now
  registered before setup continues, so the standby logs the signal and exits 0
  (Refs #13062).
