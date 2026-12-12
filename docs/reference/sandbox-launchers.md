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
