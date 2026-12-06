Added

- `launchd_labels::TA_APP` (`com.bobmatnyc.ta-app`), the Trusty Assistants desktop window's LaunchAgent, and `launchd_labels::OFF_CONVENTION_SERVICES`, the table for labels a workspace script installs outside the `com.trusty.<stem>` convention. `service_for_label` and `is_canonical_label` now find its rows; `SERVICES`, and so `tctl`'s install table, is unchanged (#12453).
