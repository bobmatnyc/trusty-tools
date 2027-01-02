Changed
- The chat server no longer attaches a thread to a project on its own
  ([#14797](https://github.com/bobmatnyc/trusty-tools/issues/14797)). A new
  thread is `Unsorted`; the assistant's `--default-project` and a file from a
  document root only record a `suggestion` (`project`, `source`). The owner
  accepts it (`POST .../threads/<id>/project/accept`), dismisses it for good
  (`.../project/dismiss`), changes the project, or unlinks the thread
  (`.../project/unlink`, back to `Unsorted`). Each link change appends one
  `project_history` row (`at`, `from`, `to`, `actor`, `source`). A thread file
  written before this change loads with its project unchanged. The phone
  gateway forwards the three new routes.
