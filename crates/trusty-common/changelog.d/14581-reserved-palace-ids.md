Added

- `palace_reserved` holds the palace ids trusty-memory keeps for its own folders (`palaces`, `logs`, `backups`): `check_new_palace_id` refuses them for a new palace in every spelling, `palace_ids_in` lists the palaces in a folder, and `palace_layout_problem` describes palaces that the root in use leaves out (Refs #14581)
- `palace_registry_dir_from` keeps the root of a flat install in which a palace has the id `palaces`; a nested install keeps its root as before (Refs #14581)
