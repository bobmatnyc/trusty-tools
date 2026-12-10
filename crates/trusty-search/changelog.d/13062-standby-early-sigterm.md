Fixed

- A launchd copy standing by behind a healthy daemon now exits 0 on a SIGTERM
  that arrives before its wait loop first checks for a stop. Such a signal used
  to be recorded only for the later daemon startup, so the standby kept running
  until something killed it (Refs #13062).
