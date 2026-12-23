# Architect Communication

Unzip the distribution into a permanent directory. From that directory, install the local marketplace and plugin:

```sh
codex plugin marketplace add .
codex plugin add architect-communication@architect-local
```

Open a new Codex chat and ask “Find my local Architect and show its status.” Python 3.8+ must be on the client PATH. Other local hosts that support Agent Plugins 1.0 can load the directory under plugins/.

**Fleet discovery.** On each call, the plugin asks the locally installed Trusty MPM CLI for its registered supervisor (`tm fleet status --json`). It checks the allowlist, supervisor profile, live session, launch stamp and binding. It then launches that installation’s scripts/architect-mcp.py over stdio. The supervisor can live anywhere and use a custom session name. This requires a version of tm that returns these checks and uses the local Unix socket for daemon access.

**Independent instances.** A compatible instance can listen at `$XDG_RUNTIME_DIR/architect-communication/<name>.sock`, or `~/.local/run/architect-communication/<name>.sock` when XDG_RUNTIME_DIR is unset. The instance owner creates the directory with mode 0700. The plugin verifies directory and socket ownership, probes each socket with MCP initialize and tools/list, and requires architect_status, architect_send and architect_get_reply. Use AF_UNIX stream sockets with one UTF-8 JSON-RPC object per line. An instance can come online after the client starts. An instance outside the fleet must expose this socket to be discoverable.

**Selection.** architect_discover returns fleet:<absolute project path> or socket:<name>. Pass that ID as instance to select a target. If there are several, calls without a target fail. Keep the ID with the message receipt for reply polling. The plugin contacts only local endpoints and uses the existing Architect message queue through its MCP API.
