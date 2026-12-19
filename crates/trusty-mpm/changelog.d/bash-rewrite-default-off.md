Changed
- `tm hook` no longer rewrites Bash commands to pipe their output through `tm compress` unless `TRUSTY_MPM_BASH_REWRITE` is set to `1`, `true`, `yes` or `on`. The heavy-build lease is unchanged. The opportunity ledger records an unwrapped call as `rewrite_off`
