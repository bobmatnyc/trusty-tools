Added
- The MCP tool `savings_trend` returns the tool-output compression savings per day for up to 14 days, with the same totals as `tm savings status`. The daemon keeps the figures and reads only new ledger rows ([#11038](https://github.com/bobmatnyc/trusty-tools/issues/11038))
- `tm savings status` and `tm doctor` count a `compress` row whose `tokens_saved` is `null` instead of dropping the row, and `tm savings status` prints for how many rows of a day the saved tokens are unknown ([#11038](https://github.com/bobmatnyc/trusty-tools/issues/11038))
