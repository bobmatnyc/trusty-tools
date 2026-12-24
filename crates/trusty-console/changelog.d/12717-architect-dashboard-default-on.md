Changed
- The `architect-dashboard` feature is now on by default, so a default console build carries the Architect dashboard (#12717). It still mounts only when `ARCHITECT_PROJECT_DIR` names an existing directory; with it unset, `/tools/architect/` answers 404.
