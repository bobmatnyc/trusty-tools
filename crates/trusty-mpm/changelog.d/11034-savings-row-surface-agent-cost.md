Added

- New savings ledger rows name the product that wrote them (`surface`), and a `compress` row names the subagent that made the call, or `main` for the main session. A session on a model with no certain price now writes its rows: they keep their token counts and are marked `cost_unknown`. `tm savings status` and `tm doctor` count those tokens and say for how many rows the cost is unknown. Older rows read as before (refs [#11034](https://github.com/bobmatnyc/trusty-tools/issues/11034))
