Fixed
- The `direct` driver round-trip tests use POSIX `sh` stubs with a 5 s timeout, so they no longer hang 30 s on Linux hosts whose `awk` is mawk (#13353).
