Fixed

- `tm hook --pm-guard` no longer cuts a Bash command inside quoted text that follows a quoted substitution holding its own quotes. In `n="$(grep -c "can't" f)"; awk '{ print $1 "; " $2 }' f` the `;` in the awk program was read as a separator, so a read-only command reached rules with a cut-off segment and could be refused.
