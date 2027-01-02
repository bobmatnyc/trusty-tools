Security

- The project-scope gate now reads the data directory the daemon resolved at startup. Before, it resolved that directory a second time and, when that failed, mounted no gate, so every palace was served unscoped in both report and enforce mode. `AppState::with_scope_from_data_dir` now takes the data directory as an argument and always mounts the gate (Refs #14699).
