Fixed

- `apply` and `undo` move files and create folders through folders opened from the granted root without following a symlink, so a parent folder swapped for a symlink during apply can no longer send a file outside the granted folders (refs [#14734](https://github.com/bobmatnyc/trusty-tools/issues/14734))
