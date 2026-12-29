//! The savings trend's MCP tool descriptor (#11038).
//!
//! Why: the console reaches trusty-mpm through MCP tools only, and the views
//! need the trend without reading the ledger themselves.
//! What: [`savings_tools`] returns the one `savings_trend` descriptor.
//! Test: `super::tests::catalog_names_match_constant`,
//! `crate::mcp::tests::dispatch_savings_trend_tool`.

use serde_json::{Value, json};

use super::tool;

/// Build the savings trend's tool descriptor.
///
/// Test: `super::tests::catalog_names_match_constant`.
pub(super) fn savings_tools() -> Vec<Value> {
    vec![tool(
        "savings_trend",
        "Tool-output compression savings per UTC day, oldest day first, for the last 1 to 14 \
         days. READ-ONLY. Tokens and rows only, no price; the totals equal `tm savings status` \
         for the same `days`. Each day and `totals` give, per writing surface (`tm`, ...), \
         `compress_rows`, `tokens_compressed`, `tokens_saved` and `unknown_saved_rows`. \
         `tokens_saved` is null when no row says what it saved, and a minimum while \
         `unknown_saved_rows` is above 0; neither is a zero. `rewrite.state` is `on`, `off` or \
         `unknown`: whether the hook compresses Bash output, as of the day `as_of`. \
         `read_errors` is present only when the ledger could not be read; then there are no \
         figures. `opportunity_partial` marks a day whose dry-run rows were cut at the size \
         cap; the figures here are not affected. Cheap to poll: the daemon keeps the figures \
         and reads only new rows.",
        json!({
            "type": "object",
            "properties": {
                "days": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 14,
                    "description": "Days to show, ending today (UTC). Default 14. Any other value is an error."
                }
            },
            "additionalProperties": false
        }),
    )]
}
