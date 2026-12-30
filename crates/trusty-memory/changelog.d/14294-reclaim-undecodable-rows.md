Fixed

- `palace reclaim` lists a palace that has drawer rows it cannot decode as unreadable. Before, it did not count such rows, so an idle palace that held nothing else was listed as empty, and `--apply` moved it to the trash (Refs #14294).
