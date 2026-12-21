Fixed
- Three more failures append one line to `inbox/alerts.jsonl` and one to `inbox/cutover.log`: `rollback` gets no poll lock, the start script of `rollback` fails, and `cutover` refuses after the stop and cannot restart the supervisor. The alert names the state and the repair step (#13844).
- The fingerprint of a cutover or rollback refusal alert holds the time and the pid, so two refusals never share one (#13844).
- A refused `rollback` no longer says that nothing wakes the fleet when a Python poller may still be up (#13844).
