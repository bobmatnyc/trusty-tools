Fixed
- A message the secondary guard brings in no longer counts as the owner's: `pending-hook-dedupe` records no owner signal, acks no reminder and adds a `GUARDED TURN:` context line, `turn-record` writes `owner_turn: false`, and an IL-block reply to it advances the dashboard footer cycle. A staged request that is malformed or unreadable counts the same way (#13875).
- `instructions intake`, the instruction source check and hydrate's `--since auto` no longer take a secondary user's message for the owner's, whether the marker is in the message or in the guard's hook context (#13875).
