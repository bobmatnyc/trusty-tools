Fixed

- Bare `tctl config` no longer exits 2 because trusty-events is absent. `tctl install` never installs that internal member, so a bare run now leaves it out of the report when it is absent. It is still `FAILED` when it is present but broken, when its presence cannot be read, or when it is named. Any other absent member still makes the command exit 2 (#13859).
