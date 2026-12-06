Changed

- The console raises its open-file soft limit to `min(8192, hard limit)` at startup, before the token check and bind; it never lowers the limit or changes the hard limit, and a refused `setrlimit` prints one stderr line and startup continues (#12717)
