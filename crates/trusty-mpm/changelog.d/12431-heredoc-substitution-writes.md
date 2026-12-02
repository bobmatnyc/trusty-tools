Security
- `tm hook --pm-guard` now refuses a trust-anchor or main-checkout source write placed inside `$( )` or backticks in an unquoted here-document body (`cat <<E`). Bash runs those substitutions; the guard skipped them with the rest of the body. A quoted-delimiter body (`<<'E'`) stays data, and a substitution in an unquoted body that never closes is refused (#12431).
