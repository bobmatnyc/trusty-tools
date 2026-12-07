Added
- `[pm] task_ref_mode = "warn" | "refuse"` in `~/.trusty-mpm/config.toml` sets what a relay or PM dispatch with no `Task: <id>` Intent Ledger reference gets; the default is `warn`. A `config.toml` that exists but cannot be read or parsed falls back to the compiled default and logs a warning naming the setting ([#12897](https://github.com/bobmatnyc/trusty-tools/issues/12897)).
