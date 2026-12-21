Fixed

- `trusty-replay` restores Python's default `sys.excepthook` before it runs a probed script, so an uncaught exception no longer writes an Ubuntu crash report or opens a crash dialog ([#13841](https://github.com/bobmatnyc/trusty-tools/issues/13841))
