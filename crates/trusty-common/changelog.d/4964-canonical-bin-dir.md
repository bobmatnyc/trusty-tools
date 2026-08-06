Added

- `update::canonical_bin_dir` / `canonical_bin_dir_from` — the ONE resolver for
  the `cargo install` destination (`$CARGO_HOME/bin`, falling back to
  `~/.cargo/bin`, with an empty `CARGO_HOME` treated as unset). Five modules
  hand-rolled this rule with four different fallbacks; divergent copies of one
  rule are how the installer's write paths came to disagree about where binaries
  live. `candidate_bin_dirs` now derives its cargo entry from it and keeps
  `~/.local/bin` as the second read candidate — the list is deliberately not
  collapsed here (#4964)
- `update::restart_self_or_hint`, split out of `upgrade_and_restart` so the
  `cargo install` half and the restart half are separately callable. Its doc
  now states the restriction the split makes visible: it restarts the CALLING
  process via `exit(1)`, so it is correct only for a caller running inside the
  supervised daemon, and degrades to a printed hint everywhere else (#4964)
