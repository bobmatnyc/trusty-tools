# Trusty Assistants desktop window (`trusty-assistants-app`)

`Trusty Assistants.app` is a Tauri window around the Trusty Assistants chat
server at `http://127.0.0.1:47617` (#12453). The window holds no UI of its own.
The page comes from the Python chat server
(`crates/trusty-assistants/prototype/chat/server.py`), which runs as the
LaunchAgent `com.bobmatnyc.ta-chat` in front of `com.bobmatnyc.ta-console`.

- Crate: [`crates/trusty-assistants-app/`](../../crates/trusty-assistants-app/)
- Bundle id: `com.trusty.trusty-assistants.gui`. The September `Trusty Agents.app`
  (`com.trusty.assistant`) is a different, retired app; this one does not
  replace or reuse it.
- Installed path: `~/Applications/Trusty Assistants.app`
- LaunchAgent: `com.bobmatnyc.ta-app`, template
  [`launchd/com.bobmatnyc.ta-app.plist.in`](../../crates/trusty-assistants-app/launchd/com.bobmatnyc.ta-app.plist.in)
  (RunAtLoad, KeepAlive `SuccessfulExit` false, `LimitLoadToSessionType` Aqua,
  `ProcessType` Interactive)
- Logs: `~/Library/Logs/trusty-assistants-app/stdout.log` and `stderr.log`

When the server is down at launch, the window shows a short waiting page and
probes the port every 2 seconds. It opens the chat when a TCP connect succeeds.
After that first navigation it does not probe again, so a chat server restart
leaves a stale page until the window restarts too.

launchd relaunches the window after a crash. When the owner quits it (exit 0),
it stays closed until the next login or a `launchctl kickstart`.

## Install

Run from a checkout, with a full commit SHA on merged main:

```bash
scripts/install-trusty-assistants-app-signed.sh --git-rev <sha> --launch-agent
```

The script fetches that commit into a temp directory, runs
`cargo tauri build --bundles app -- --locked` there with a fresh target
directory, and checks the signature: the `codesign -dvv` authority must be a
Developer ID Application certificate. Tauri signs with the name-free identity
`Developer ID Application` from `tauri.conf.json`, which codesign matches to the
one such certificate in the keychain; set `APPLE_SIGNING_IDENTITY` to the
certificate's SHA-1 hash when the keychain holds more than one. It installs with `ditto` to a
staging name and a rename, never `cp`. `--launch-agent` writes
`~/Library/LaunchAgents/com.bobmatnyc.ta-app.plist`, creates the log directory
and bootstraps the job. Omit it to install the bundle only. `--dry-run` prints
the steps. It needs `cargo tauri` (`cargo install tauri-cli --version '^2' --locked`).
The mechanics and exit codes are in the script header.

## Reload and restart

Every command runs without a click from the owner.

| Change | Command |
|---|---|
| Chat server change (reload) | `launchctl kickstart -k gui/$(id -u)/com.bobmatnyc.ta-chat`, then `launchctl kickstart -k gui/$(id -u)/com.bobmatnyc.ta-app` |
| Window reload | `launchctl kickstart -k gui/$(id -u)/com.bobmatnyc.ta-app` |
| New app build (restart) | `scripts/install-trusty-assistants-app-signed.sh --git-rev <new-sha>`, then `launchctl kickstart -k gui/$(id -u)/com.bobmatnyc.ta-app` |

There is no reload verb in the app or in `ta`. `launchctl kickstart -k` is the
only reload path.

## Logs

```bash
tail -n 50 ~/Library/Logs/trusty-assistants-app/stderr.log
launchctl print gui/$(id -u)/com.bobmatnyc.ta-app | grep -E 'state =|last exit'
```

The window logs one line when the server is unreachable at launch, and one
line if navigation to it fails.

## CI

The crate is a Tauri app, so it gets the same treatment as `trusty-code-gui`:
it is left out of `default-members`, excluded from every headless
`--workspace` job, and built by its own `assistants-app` job, which installs
WebKit2GTK and runs `cargo clippy` and `cargo test` for the crate
(`.github/workflows/ci.yml`).
