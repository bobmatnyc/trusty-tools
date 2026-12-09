Fixed

- The bundled Architect `task_tag.py` and the daemon and PM-hook `[pm] task_ref_mode` read (through `trusty-architect`) no longer degrade `refuse` to `warn` for a multi-line array, a `[pm]` line inside a multi-line string, or a UTF-8 BOM before `[pm]` (closes [#12968](https://github.com/bobmatnyc/trusty-tools/issues/12968)).
