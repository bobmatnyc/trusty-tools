Fixed

- `tm hook --pm-guard` no longer cuts a Bash command inside quoted text that follows a quoted substitution holding its own quotes. In `n="$(grep -c "can't" f)"; awk '{ print $1 "; " $2 }' f` the `;` in the awk program was read as a separator, so a read-only command reached rules with a cut-off segment and could be refused.
- The destructive-delete rule no longer refuses a `find -exec` that runs no delete, such as `find docs -name '*.md' -exec grep -l x {} \;`. The `\` left where the command is cut at its `\;` did not lex, so the search was refused as an unresolved delete. `find -exec rm {} \;`, a shell string that names a delete, and `-delete` are still refused.
