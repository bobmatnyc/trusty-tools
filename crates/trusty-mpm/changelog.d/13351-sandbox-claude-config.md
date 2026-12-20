Security
- A sandboxed `tm session start` (`scripts/sandbox_daemon.sh`) no longer rewrites the operator's live `claude-config/settings.json`: in a sandbox the launch's user-tier config dir is never one outside the sandbox dir, and the #12077 settings migration skips any user-tier file outside it. The launcher's client line now pins `CLAUDE_CONFIG_DIR` inside the sandbox (#13351).
