Fixed

- `apply` and `undo` move files, create folders and remove created folders through folders opened from the granted root without following a symlink, so a parent folder swapped for a symlink during apply or undo can no longer send a file to, or remove a folder from, outside the granted folders (refs [#14734](https://github.com/bobmatnyc/trusty-tools/issues/14734))
