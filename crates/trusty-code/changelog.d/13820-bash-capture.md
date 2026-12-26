Fixed

- The `bash` tool keeps the first and the last 50 KiB of a stream over its 100 KiB cap, with a marker that counts the omitted bytes, and adds a `truncated: <streams>` line. It now reads both pipes to the end, so a command that writes more than the pipe buffer no longer blocks until the timeout. A process ended by a signal reports `signal: <N>` and `exit_code: none` instead of `exit_code: -1`. A timeout still returns an error, and that error now carries the output captured before the kill and ends with `timed_out: true`. (#13820)
