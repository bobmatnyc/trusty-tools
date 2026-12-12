Fixed
- The pane classifier no longer raises an `error` alert for an `Error: Exit code N` line, which is a session's own failed command. `Traceback` and `API Error` still alert, matching the Python poller (`fleet-poll.py` 212bfadc84). The classifier parity goldens are regenerated from that prototype (#13398).
