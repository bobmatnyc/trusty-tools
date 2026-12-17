Fixed
- The shadow poller now raises a one-time reminder that the owner acked before the shadow's next look, once, with the live poller's fingerprint. A reminder acked while still pending is not raised; repeating reminders are unchanged (#13661).
