Fixed
- Tests: the warm-boot probe-stall tests restore `TRUSTY_DISABLE_WATCHER` and `TRUSTY_DATA_DIR` when they end, so later tests in the same test binary start real watchers; the park/decommission tests wait, with a time limit, for their watchers to start; and the standby SIGTERM test signals only once the standby is waiting ([#12754](https://github.com/bobmatnyc/trusty-tools/issues/12754))
