Fixed
- Two `keep_guard` build-lease tests wait a bounded time for the lock instead of racing it, which reduces their intermittent failures; this is a partial fix for #10429.
