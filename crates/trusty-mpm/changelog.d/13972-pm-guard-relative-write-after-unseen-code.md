Fixed

- pm-guard: a relative write after code the guard does not read is judged as after a `cd`, so `. ./x.sh; tee config.toml`, `trap 'cd X' DEBUG; tee config.toml` and a write after zsh glob-qualifier code are refused when the name could be a trust anchor (#13972).
- pm-guard: a sourced file the guard reads in full and finds free of directory changes, handlers, aliases, further sources, `eval`, `exec` and qualifier text does not count as unseen code, so `. ~/.cargo/env; cargo build | tee build.log` stays allowed. A missing or unreadable file, a non-literal or `..` path, a second source, a `HOME` binding, or a write to the sourced path keeps it unseen (#13972).
