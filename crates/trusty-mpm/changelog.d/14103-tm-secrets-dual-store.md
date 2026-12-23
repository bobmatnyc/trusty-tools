Added

- `tm secrets set` against a daemon that mirrors to 1Password prints one line per store (`keychain saved`, `onepassword conflict (reconciliation_needed)`) and succeeds only when both stores confirm (#14103).
- `tm secrets set --json` prints one bridge-script object: `key`, `ok`, `outcome`, `reconciliation_needed`, `exit`, `backends`; never a value or mask (#14103).
- `tm secrets set` exit statuses: 0 ok, 3 conflict, 4 reconciliation needed, 5 failed or partial, 6 stopped, 1 error, 2 usage; precedence 4, 5, 3, 6, listed under `--help` (#14103).
