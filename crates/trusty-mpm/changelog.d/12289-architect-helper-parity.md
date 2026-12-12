Fixed
- The shipped Architect `architect_config.py` reads `briefs_archive_root` from `local/architect.json` again, with `ARCHITECT_BRIEFS_ARCHIVE` as the override, and exports `DEFAULT_PROJECTS_ROOT` and `DEFAULT_CLAUDE_CONFIG_DIR` (#12289).
- The shipped `task_tag.py` reads base-34 dashboard ids (`Task: Tgh`), exports `VOICE_RE`, and its `mode()` reads `$TASK_TAG_MODE`, then `local/task-mode`, when `[pm] task_ref_mode` is unset. `relay-check` still reads only `[pm] task_ref_mode` (#12289).
