Fixed
- Architect Live view: shows the age of the snapshot it displays and, when the server marks the snapshot stale or its build failed, an alert banner with the error and the last good snapshot time; "All sources live." no longer shows over a stale snapshot. A server that sends no `meta` sees no change ([#12718](https://github.com/bobmatnyc/trusty-tools/issues/12718))
