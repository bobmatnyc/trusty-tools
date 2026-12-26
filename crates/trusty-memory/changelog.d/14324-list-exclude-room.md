Added

- `memory_list` takes an optional string `exclude_room`: the list leaves out every drawer in the room of that name, in every wing (or in `wing` when given), before `limit` and the reply ceiling. Case and surrounding spaces are ignored, and a name no room has leaves out nothing. The reply echoes the name as `exclude_room`; a daemon without the argument ignores it and omits that field. A blank or non-string value is an error, and so is a room registry that cannot be read in full. Without the argument the list is unchanged (Refs #14324).
