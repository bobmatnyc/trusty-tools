Fixed

- On a host with no cargo on PATH, the skipped trusty-browser part of the Architect setup prints as info and no longer makes `tctl install` exit 2 ([#12894](https://github.com/bobmatnyc/trusty-tools/issues/12894))
- When tm's deployment check finds a gap, `tctl install` now runs `tm validate --repair` once, with the placed `tm` and the directory the check ran in, and prints each settings file the repair wrote and the `outputStyle` it holds, read back from disk. A repair that cannot run, fails, or leaves the gap still exits 2 and prints the exact repair command ([#12893](https://github.com/bobmatnyc/trusty-tools/issues/12893))
