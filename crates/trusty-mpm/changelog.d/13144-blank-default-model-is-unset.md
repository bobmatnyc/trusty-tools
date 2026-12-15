Fixed
- An empty or whitespace-only `default_model` in `config.yaml` or a project `.trusty-mpm.toml` now counts as unset, so a launch falls back to the next model setting instead of passing `--model ""`. A blank project value no longer hides the host value (#13144).
- The `config_write` MCP tool clears `default_model` when given an empty or whitespace-only string; `config_read` then shows `null` (#13144).
