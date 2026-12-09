Fixed

- `[pm] task_ref_mode = "refuse"` no longer applies as `warn` when the key follows a multi-line array whose element line starts with `[`, a `[pm]` line inside a multi-line string, or a UTF-8 BOM (closes [#12968](https://github.com/bobmatnyc/trusty-tools/issues/12968)). `tag_mode::mode_in` skips the lines a multi-line value spans and drops the BOM; a value still open at the end of the file is a named config fault. The Python twin `task_tag.mode_in` follows the same rules.
