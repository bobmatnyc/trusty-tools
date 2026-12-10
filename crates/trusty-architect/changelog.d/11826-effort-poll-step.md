Fixed
- The poll cycle raises `effort` alerts as `fleet-poll.py`'s `effort_alerts` does: one per session the effort governor would change, keyed `<session>|<level>|<reset>`, in live, dry-run and shadow runs. The step only decides; it sends no keys and writes no state, and an error is one `effort governor ERROR` log line (#11826).
