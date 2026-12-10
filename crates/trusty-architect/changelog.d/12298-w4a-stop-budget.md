Added
- `il::hook_stop::run_hook_bounded`, the unwired hook entry: a Stop hook's store work runs within `HOOK_BUDGET` (1.5 s) and, past it, fails open with nothing written; every hook skip prints one `datg hook: <event> skipped: <reason>` line on stderr, never stdout (#12298 AC3).
- `il::stamp::stamp_turn_gated` and `il::act::read_acts_checked` (#12298).
