Fixed

- `trusty-console service install` now writes the assistants root of the ask daemons' launchd plists into the console's plist as `TA_ASSISTANTS_DIR`, so both use the same root (#13330). The old name `TAGENT_ASSISTANTS_DIR` is read when the new one is absent or empty.
  - A root the console's plist already sets is kept, with a warning when the ask daemons use another. To follow them, remove `TA_ASSISTANTS_DIR` from that plist, then install again.
  - With no root there, ask plists that disagree or cannot be read stop the install before anything changes.
  - Every other variable set by hand in the console's plist is still dropped, and `PATH` is written anew. The install now names the dropped variables, without their values. Note them before you run it.
  - Run `trusty-console service install` once to update an installed plist; `tctl install` and `tctl upgrade` leave an existing one unchanged.
