Fixed

- `tctl install` passes the absolute path of the binary it just placed to the
  launchd service bootstrap, instead of a bare name that
  `RealServiceEnv::run_service_install` resolved with `which`. PATH order
  decided which copy ran `service install`, and that copy bakes its own
  `current_exe()` into the plist's `ProgramArguments[0]` — so a stale binary in
  an earlier PATH directory registered itself for launchd's KeepAlive to respawn
  at every boot, indefinitely. `tctl start`, which genuinely has no
  just-installed path, keeps the PATH fallback (#4964)
- The component table's size column stat'd `<cargo bin dir>/<name>` while the
  prebuilt branch had just written `~/.local/bin`, reporting a stale copy's size
  or 0. It now stats the path the install actually returned (#4964)
- `tctl sign` with no `--dir` follows the binary instead of assuming the cargo
  bin dir: it prefers `$CARGO_HOME/bin` and falls back to the downloader's
  `~/.local/bin`. On a host provisioned by `tctl install` it used to fail with
  "no binaries found" for binaries sitting one directory over. The post-install
  signing hook's set loop likewise signs beside the primary binary's real
  location rather than a fixed `install_dir`, which on the cargo-install
  fallback signed stale copies and left the just-installed set unsigned (#4964)
