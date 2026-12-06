Added

- `tm doctor` has a `console_launchd` row for the trusty-console LaunchAgent: it fails when the label is disabled (`launchctl print-disabled`), warns when the plist is missing or not loaded, and is `Ok` when the job is loaded or trusty-console is not installed; off macOS it is not applicable (#12849)
- `tm doctor --fix --only console_launchd --yes` restores the job: `launchctl enable`, then `launchctl bootstrap` of the existing plist, which is never rewritten, or `trusty-console service install` when the plist is missing. A launchctl failure is reported with its stderr, a load counts only when `launchctl print` then finds the label, and a healthy job gets no step (#12849)
