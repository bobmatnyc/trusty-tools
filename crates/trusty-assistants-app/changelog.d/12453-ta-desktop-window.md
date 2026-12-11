Added

- **New crate: the `Trusty Assistants.app` desktop window.** A Tauri 2 shell
  whose one window loads the Trusty Assistants chat server at
  `http://127.0.0.1:47617`. It has no frontend build. When the server is down
  at launch, the window shows a bundled waiting page and probes the port every
  2 seconds until it answers. Bundle id `com.trusty.trusty-assistants.gui`,
  signed by a Developer ID Application certificate, named without a person
  or team in `tauri.conf.json`. Installed by
  `scripts/install-trusty-assistants-app-signed.sh --git-rev <sha>`, which can
  also write and bootstrap the `com.bobmatnyc.ta-app` LaunchAgent
  (`--launch-agent`). Reload and restart are `launchctl kickstart -k` only:
  `docs/reference/ta-app.md`
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453))
