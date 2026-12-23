Fixed

- `ta --version` no longer reports an earlier install's commit after a
  `cargo install --git` into a shared `CARGO_TARGET_DIR`
  ([#11733](https://github.com/bobmatnyc/trusty-tools/issues/11733)). The
  build script watched the earlier checkout's `.git/HEAD`, which no later
  install touches, so cargo reused that build's stamp. For a source cargo
  unpacked itself (a git checkout or a registry package) the script now
  prints no rerun rule, and cargo reruns it when the rev or version changes.
- A package with no `.git` of its own, such as a crates.io package, reports its
  commit as `unknown` instead of the SHA and dirty flag of a repository it
  happens to sit inside. The git values are read only when that repository
  tracks the package's `Cargo.toml`.
- Upgrade note: a shared `CARGO_TARGET_DIR` that already holds a build from
  before this fix keeps the old stamp on the first manual install, because
  cargo still checks the old build's rerun rules. Run
  `cargo clean -p trusty-assistants --release` once in that directory before
  the install. The signed install script does not use a shared target
  directory and needs no step.
