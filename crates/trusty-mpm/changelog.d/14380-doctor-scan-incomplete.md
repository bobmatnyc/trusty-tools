Fixed

- `tm doctor`'s `worktree_disk` row reports Unknown and says "scan incomplete" when git's answer was not read for every project: its time limit passed, or a git call did not start, was killed, or left its output open. It used to size only the projects it read and word that as the total, or report OK when it read none (Refs #14380).
- A git call refused because its deadline had already passed is logged at debug. It used to log a WARN that a git process was killed, one for each skipped project, though none had started (Refs #14380).
