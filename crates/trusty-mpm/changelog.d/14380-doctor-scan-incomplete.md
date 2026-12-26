Fixed

- `tm doctor`'s `worktree_disk` row reports Unknown and says "scan incomplete" when its time limit passes before every project's worktrees are listed. It used to size only the projects it reached and word that as the total, or report OK when it reached none (Refs #14380).
- A git call refused because its deadline had already passed is logged at debug. It used to log a WARN that a git process was killed, one for each skipped project, though none had started (Refs #14380).
