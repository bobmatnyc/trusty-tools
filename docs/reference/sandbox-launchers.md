# Sandbox launchers

A live check that needs an isolated daemon starts it with one of these `scripts/` launchers (#9121). A hand-built daemon inherits bot tokens, loads a local `.env` override file at or above its cwd (#9161), and reaches the per-user Keychain.

| Launcher | Starts |
|---|---|
| `sandbox_daemon.sh` | tm |
| `sandbox_search_daemon.sh` | trusty-search |
| `sandbox_code_daemon.sh` | tcode (#6637) |
| `sandbox_secrets_console.sh` | trusty-secrets and console (#9793) |
| `sandbox_computer_daemon.sh` | trusty-computer (#11460) |
| `sandbox_browser_daemon.sh` | trusty-browser broker, `test-seams` build only (#14102) |
| `sandbox_assistants_ask.sh` | `ta ask` (#11650) |
| `sandbox_assistants_console.sh` | assistants console (#11749) |
| `sandbox_assistants_chat.sh` | chat server (#12453) |
| `sandbox_gateway_daemon.sh` | mobile gateway, dev only, loopback (#14756) |

`sandbox_code_daemon.sh` passes no credential by default. For a live run, three opt-ins exist (#12707):

- `--provider-key KEY` reads `OPENROUTER_API_KEY` from vault key `KEY` with `tm secrets exec`. The value goes into the daemon's environment only. No argv, file or output line holds it. Run the launcher from the checkout whose vault holds `KEY`.
- `TM_BIN=<path>` links `<dir>/bin/tm` to that binary and puts `<dir>/bin` first on the daemon `PATH`.
- `--with-memory [--memory-bin PATH]` starts a sandbox trusty-memory under `<dir>/memory` with `sandbox_memory_daemon.sh` and points the daemon's `TRUSTY_MEMORY_SOCKET` at it, so a managed session can be created. The daemon starts once that memory answers `palace_info`. `--stop DIR` stops both, each by its recorded pid.

The script header in `scripts/sandbox_code_daemon.sh` gives the full contract.

`sandbox_browser_daemon.sh` stays in the foreground, stops the broker when it is asked to or when its caller dies, and exits 0 only after the broker's pid is gone. `--stop DIR` ends a broker whose launcher was killed. It starts no browser; the caller gives Chromium its own profile.

`sandbox_search_daemon.sh` refuses a plain second start on a `--dir` whose daemon is live. Two opt-ins start a second daemon there (#13505). Each records its pid in `<dir>/sandbox.second.pid` and needs `--dir`:

- `--standby` sets the trusty-search test seam that stands in for launchd supervision. The second daemon stands by behind the first (#13062). `--stop DIR --standby` stops it alone.
- `--console-socket PATH` sets the test seam that marks `<dir>/data/trusty-search` as the production data dir and passes `--socket PATH`. The start is refused before the lock (#12840), and the refusal names the holder's pid and socket. PATH must lie under `--dir` and outside every production location.

The script header in `scripts/sandbox_search_daemon.sh` gives the full contract.
