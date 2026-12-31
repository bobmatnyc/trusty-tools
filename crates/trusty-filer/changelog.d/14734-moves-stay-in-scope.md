Fixed

- `apply` and `undo` move files, create folders and remove created folders through folders opened from the granted root without following a symlink, so a parent folder swapped for a symlink during apply or undo can no longer send a file to, or remove a folder from, outside the granted folders (refs [#14734](https://github.com/bobmatnyc/trusty-tools/issues/14734))
- `undo` sets back the modification time, to the nanosecond, of every folder that existed before `apply` and that a move, a new folder or a removed folder changed; `apply` records these times in the receipt before its first step and after its last, and a folder time changed after `apply` is kept and reported in `UndoReport::kept_times` (refs [#14734](https://github.com/bobmatnyc/trusty-tools/issues/14734))
