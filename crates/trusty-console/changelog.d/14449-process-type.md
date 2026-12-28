Fixed

- The plist `trusty-console service install` writes now declares `ProcessType` `Interactive`, so macOS no longer throttles the disk reads of the console and of the `ta` processes it starts (#14449). Run `trusty-console service install` once to update an installed plist; `tctl install` and `tctl upgrade` leave an existing one unchanged.
