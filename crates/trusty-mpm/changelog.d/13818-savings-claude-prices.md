Fixed

- New savings ledger rows use the published input price of the session's exact Claude version. A session on an unlisted Claude version, or on Haiku 5.5 (priced by prompt size), gets no price from an older version: its rows keep their token counts and are marked `cost_unknown`. Rows already in the ledger are not rewritten (refs [#13818](https://github.com/bobmatnyc/trusty-tools/issues/13818))
