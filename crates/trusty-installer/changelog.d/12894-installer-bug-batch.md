Fixed

- On a host with no cargo on PATH, the skipped trusty-browser part of the Architect setup prints as info and no longer makes `tctl install` exit 2 ([#12894](https://github.com/bobmatnyc/trusty-tools/issues/12894))
- When tm's deployment check finds a gap, `tctl install` now prints the exact repair to paste, with the placed `tm` and the directory the check ran in; it does not run the repair itself ([#12893](https://github.com/bobmatnyc/trusty-tools/issues/12893))
