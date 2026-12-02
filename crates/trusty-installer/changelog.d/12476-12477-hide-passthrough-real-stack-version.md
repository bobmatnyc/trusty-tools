Fixed
- `tctl --help` no longer describes the member passthrough or Phase-0 stubs. `tctl <member> <verb>` still exits 2, and now names the command to run instead, such as `trusty-memory doctor` or `tctl doctor --self-check trusty-memory`, on stderr (or as `use_instead` with `--json`) (#12476).
- `tctl version` reports `stack_version: 2.0.0`, the stack release named by `STACK_VERSION` in `stable_set.rs`, instead of the `0.0.0-scaffold` placeholder. The public `commands::version::PHASE0_STACK_VERSION` constant is removed (#12477).
