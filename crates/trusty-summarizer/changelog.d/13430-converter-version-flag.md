Fixed

- `trusty-summarizer-convert --version` (and `-V`) prints `trusty-summarizer-convert <version>` and exits 0; it no longer writes the worker hello line and waits on stdin. The host still starts the worker with no arguments (#13430)
