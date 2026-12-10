Added

- New `tm-guards` skill: report a guard refusal verbatim to the Architect first, then the switches narrowest first (`[pm_guard.rules] <key> = false`, per-process env vars, `[pm_guard] enabled = false`, `TRUSTY_MPM_DISABLE_HOOKS`), the checks with no switch, who may switch, what to record, and how to switch one rule off and back on with `tm doctor` ([#13268](https://github.com/bobmatnyc/trusty-tools/issues/13268))
