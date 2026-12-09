Fixed
- Tests: the two session-ref tests that read `$HOME` twice now run serialized, and the socket cutover test keeps its socket under a short `/tmp` root so a long checkout path cannot overflow `sun_path` ([#10429](https://github.com/bobmatnyc/trusty-tools/issues/10429), [#13027](https://github.com/bobmatnyc/trusty-tools/issues/13027))
