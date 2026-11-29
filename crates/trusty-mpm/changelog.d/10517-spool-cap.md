Fixed
- The action-event spool is capped at 64 MB or 14 days, whichever limit is hit: each start deletes the oldest saved-event files first and logs one line with the count, bytes, reason and the oldest and newest file dropped; a file that cannot be deleted is logged and kept ([#10517](https://github.com/bobmatnyc/trusty-tools/issues/10517))
