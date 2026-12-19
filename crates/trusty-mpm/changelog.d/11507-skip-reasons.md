Changed

- `tm savings status` names why a Bash command was not compressed. The single `chained` skip reason is split into one name per cause (`line_break`, `file_redirect`, `fd_redirect`, `substitution`, `quoted_operator`, `program_not_allowed`, `isolated_chain` and others). Which commands are compressed does not change, and older `chained` rows still count ([#11507](https://github.com/bobmatnyc/trusty-tools/issues/11507))
