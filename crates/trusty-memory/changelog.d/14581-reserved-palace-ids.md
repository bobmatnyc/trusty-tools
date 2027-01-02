Fixed

- A new palace can no longer have an id that trusty-memory uses for its own folders (`palaces`, `logs`, `backups`), in any spelling. Create, project pin, derived name, rename, restore and `import kuzu` refuse it with an error that names the rule, before anything is written. A palace that already has such an id stays listed, readable and writable and can be renamed (Refs #14581)
- A flat data folder with a palace that has the id `palaces` keeps its palace root after a restart, so every palace beside it is served (Refs #14581)
- `memory.health` answers `degraded`, and the log carries an error, when palaces on disk are not served from the root in use; the text names them and the way back. The daemon now logs its palace root at start (Refs #14581)
- A palace whose folder holds other palaces is not renamed, deleted (`force` included) or offered by `palace reclaim` (Refs #14581)
