Fixed
- `trusty-architect-session init` no longer lifts the PM guard by default (owner ruling Dca A). It writes `env.TRUSTY_MPM_PM_UNRESTRICTED=1` only with `--guard-lift` or `ARCHITECT_GUARD_LIFT=1`, and never removes or changes a key already set. `doctor` reports the lift as an `INFO     guard lift: lifted|off` line and no longer fails without it (#13749).
