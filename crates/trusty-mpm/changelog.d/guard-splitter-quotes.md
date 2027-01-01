Fixed

- The destructive-delete rule in `tm hook --pm-guard` no longer refuses a `find -exec` that runs no delete, such as `find docs -name '*.md' -exec grep -l x {} \;`. The segment splitter cuts the command at its `\;`, and the `\` left at the end of the `find` part could not be parsed, so the search was refused as an unresolved delete. The rule now reads the whole `find`, past every `\;`. It still refuses a `-delete`, an `-exec` of `rm` or another delete verb, a shell string that names one, and any later word holding a `$` or a brace list such as `{a,b}`.
