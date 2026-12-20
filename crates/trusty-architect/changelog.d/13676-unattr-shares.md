Fixed
- The Rust dashboard fills `movement.tokens.unattr_pct`: the production views read the session registry (`SESSIONS_DIR`, else the config dir's `claude-config/sessions`) for `names` and fold the 7-day token-ledger session share by registry name, cached 60 s, for `shares`, as the Python server does. No `tmux` or `tm` call is made on this path (#13676).
