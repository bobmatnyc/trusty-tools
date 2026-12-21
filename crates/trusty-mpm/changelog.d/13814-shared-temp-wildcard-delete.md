Fixed
- `tm hook --pm-guard` refuses an `rm` with a wildcard directly under a shared temp root, `/tmp/` or `/var/folders/<x>/<y>/T/` (for example `rm -f /tmp/abc-*` or `rm -rf /var/folders/*/*/T/tmp.*`), because it deletes other sessions' files. The refusal names the safe form: `d=$(mktemp -d)`, then `rm -rf "$d"`. BASE-AGENT carries the same temp-file rule (#13814).
