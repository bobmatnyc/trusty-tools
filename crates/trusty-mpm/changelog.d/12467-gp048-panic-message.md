Fixed
- The `tm hook --egress-guard` deny printed when the guard itself panics now says the guard panicked (an internal guard error, not a policy match), names GP-048, and points at the `report_bug` MCP tool. The call is still denied; no behaviour changed (#12467).
