Changed
- `tm hook` no longer rewrites Bash commands to pipe their output through `tm compress` unless `TRUSTY_MPM_BASH_REWRITE` is set to `1`, `true`, `yes` or `on`. While the rewrite is on, the output gets no result check: the rewritten command's output is not checked against the raw output. The heavy-build lease is unchanged. The opportunity ledger records an unwrapped call as `rewrite_off`
