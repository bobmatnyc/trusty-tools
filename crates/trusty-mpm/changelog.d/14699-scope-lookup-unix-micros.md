Fixed
- `scope.binding_lookup` now reads each chain entry's start time as microseconds since the Unix epoch on Linux as on macOS, and checks it against the live process before matching. On Linux it had compared that value with clock ticks since boot, so no session ever bound (refs [#14699](https://github.com/bobmatnyc/trusty-tools/issues/14699))
