Changed

- The commit hook's `tasks.db` write keeps its 10 s `sqlite3` limit as a named constant behind a test seam, so its NUL test no longer fails when slow disk writes take longer than that limit (Refs [#13796](https://github.com/bobmatnyc/trusty-tools/issues/13796))
