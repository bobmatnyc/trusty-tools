Added
- `tm doctor` shows tool-output savings per tool (`savings_by_tool`) and per subagent (`savings_by_subagent`) over the last 7 days, and `tm doctor --json` prints the whole report as one JSON document with those figures in `data` ([#10973](https://github.com/bobmatnyc/trusty-tools/issues/10973))
- `tm hook` stores the subagent's name on each opportunity row, and `tm savings status --by subagent` groups by it; rows without a name show as `unknown` ([#10973](https://github.com/bobmatnyc/trusty-tools/issues/10973))
- A day cut by the 8 MiB opportunity cap shows as `PARTIAL` with the share of rows dropped, and figures that miss rows print as `>=` ([#10973](https://github.com/bobmatnyc/trusty-tools/issues/10973))
- `tm doctor` says when the automatic Bash rewrite is off and no longer warns about missing `compress` rows then; with the rewrite on and no rows it still warns ([#10973](https://github.com/bobmatnyc/trusty-tools/issues/10973))
