Fixed

- `launchd_labels` now registers `com.trusty.perf-monitoring` (constant `PERF_MONITORING`, a `SERVICES` row with member `perf-monitoring`), the label of the perf-monitoring timer that `scripts/perf_timer_install.sh` installs. The workspace label scan accepted no unregistered label, so it failed on that script, its self-test and `scripts/launchd/com.trusty.perf-monitoring.plist` (Refs [#13411](https://github.com/bobmatnyc/trusty-tools/issues/13411))
