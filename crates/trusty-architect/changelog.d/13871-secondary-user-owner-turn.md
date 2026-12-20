Fixed
- A prompt that starts with `[SECONDARY USER <name> via ...]` no longer counts as an owner turn: `pending-hook-dedupe` records no owner signal, acks no reminder and prints no `NAMES` line for it, `turn-record` writes `owner_turn: false`, and an IL-block reply to it advances the dashboard footer cycle (#13871).
