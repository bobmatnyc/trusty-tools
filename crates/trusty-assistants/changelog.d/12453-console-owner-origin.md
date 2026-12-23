Security

- Each owner-channel write-approval propose and grant writes one `info` audit line on target `ta::owner_audit` into the ask daemon's log: time, instance, action kind, action id, thread and the ask's origin. The daemon does not know a console peer's login or node; trusty-console's per-ask log line records those ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)).
