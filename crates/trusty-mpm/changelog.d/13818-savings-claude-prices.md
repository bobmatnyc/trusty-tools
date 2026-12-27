Fixed

- New savings ledger rows use the published input price of the session's exact Claude version. A session on an unlisted Claude version, or on Haiku 5.5 (priced by prompt size), logs a warning and writes no row instead of a row at an old price. Rows already in the ledger are not rewritten (refs [#13818](https://github.com/bobmatnyc/trusty-tools/issues/13818))
