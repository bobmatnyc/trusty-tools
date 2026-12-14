# Sandbox launchers

A live check that needs an isolated daemon starts it with one of these `scripts/` launchers (#9121). A hand-built daemon inherits bot tokens, loads a local `.env` override file at or above its cwd (#9161), and reaches the per-user Keychain.

| Launcher | Starts |
|---|---|
| `sandbox_daemon.sh` | tm |
| `sandbox_search_daemon.sh` | trusty-search |
| `sandbox_code_daemon.sh` | tcode (#6637) |
| `sandbox_secrets_console.sh` | trusty-secrets and console (#9793) |
| `sandbox_computer_daemon.sh` | trusty-computer (#11460) |
| `sandbox_assistants_ask.sh` | `ta ask` (#11650) |
| `sandbox_assistants_console.sh` | assistants console (#11749) |
| `sandbox_assistants_chat.sh` | chat server (#12453) |

`sandbox_code_daemon.sh` passes no credential by default. For a live run, three opt-ins exist (#12707):

- `--provider-key KEY` reads `OPENROUTER_API_KEY` from vault key `KEY` with `tm secrets exec`. The value goes into the daemon's environment only. No argv, file or output line holds it. Run the launcher from the checkout whose vault holds `KEY`.
- `TM_BIN=<path>` links `<dir>/bin/tm` to that binary and puts `<dir>/bin` first on the daemon `PATH`.
- `--with-memory [--memory-bin PATH]` starts a sandbox trusty-memory under `<dir>/memory` with `sandbox_memory_daemon.sh` and points the daemon's `TRUSTY_MEMORY_SOCKET` at it, so a managed session can be created. The daemon starts once that memory answers `palace_info`. `--stop DIR` stops both, each by its recorded pid.

The script header in `scripts/sandbox_code_daemon.sh` gives the full contract.
