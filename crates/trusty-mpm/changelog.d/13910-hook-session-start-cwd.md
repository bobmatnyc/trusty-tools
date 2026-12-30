Fixed

- A session registered by the `SessionStart` hook records the folder Claude Code
  reports in the payload as its workdir, not the folder the hook process runs in
  (#13910). A missing or unusable folder still falls back to the process folder.
