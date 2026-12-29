Changed
- `tm-workflow` states when the full regression runs: on the exact release candidate commit before a version is published, never on a single PR or an ordinary batch. A batch gets one combined CI run, and its remote run holds only what CI does not run. `tm-init` adds a one-line pointer to a project's `CLAUDE.md` ([#14240](https://github.com/bobmatnyc/trusty-tools/issues/14240)).
