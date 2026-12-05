Fixed
- `browser_close_tab` closes a tab the session opened even after the tab's 60-second lease expired. It used to answer `TabNotLeased`, and the tab stayed open with no way to close it. A tab this session did not open, or one another session now leases, is still refused `TabNotLeased` ([#12716](https://github.com/bobmatnyc/trusty-tools/issues/12716)).
