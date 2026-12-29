Fixed

- `LaunchdConfig::render_plist` writes `ProcessType` `Interactive` for the console's job, by the new `launchd_labels::process_type_for_label`; every other job's plist is unchanged (#14449).
