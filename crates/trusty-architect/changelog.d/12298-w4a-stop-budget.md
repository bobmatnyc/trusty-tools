Added
- `il::hook_stop::run_hook_bounded`, the unwired hook entry: a Stop hook's ledger resolution and store work run on a worker within `HOOK_BUDGET` (1.5 s); past it the hook returns at once, with nothing written when no write had started, or reported as still writing when one had; every hook skip prints one `datg hook: <event> skipped: <reason>` line on stderr, never stdout (#12298 AC3).
- `il::stamp::stamp_turn_gated` and `il::act::read_acts_checked` (#12298).
