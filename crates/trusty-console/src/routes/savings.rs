//! `GET /api/console/savings`, the Savings view's one read route (#11038).
//!
//! Why: the console reaches trusty-mpm through its MCP tools only (#1104), as
//! `routes::disk` does. The daemon keeps the figures, so a call here is cheap.
//! What: [`trend_handler`] returns the `savings_trend` tool's JSON unchanged.
//! Every failure is a status plus `{status, hint}`, so the page never takes a
//! missing answer for a zero. The daemon's own error text stays in the log: it
//! can name a path.
//! Test: the `tests` module below; `tests/savings_mcp_bridge.rs` drives the
//! route end to end.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::mcp_handle::McpHandleError;
use crate::routes::sessions::mpm_handle;
use crate::server::AppState;

/// The trusty-mpm MCP tool this route proxies.
const SAVINGS_TREND_TOOL: &str = "savings_trend";

/// Longest trend the tool answers, and the default.
const MAX_DAYS: u32 = 14;

/// `days` as text, so a value that is no number gets this route's own answer.
#[derive(Debug, Default, Deserialize)]
pub struct TrendQuery {
    days: Option<String>,
}

/// A status with a `{status, hint}` body.
fn failure(code: StatusCode, status: &str, hint: &str) -> Response {
    (code, axum::Json(json!({ "status": status, "hint": hint }))).into_response()
}

/// The `days` to ask for; `None` when it is not a whole number from 1 to
/// [`MAX_DAYS`].
///
/// Test: `days_default_to_14_and_stay_in_range`.
fn parse_days(query: &TrendQuery) -> Option<u32> {
    match query.days.as_deref() {
        None => Some(MAX_DAYS),
        Some(text) => text
            .parse::<u32>()
            .ok()
            .filter(|days| (1..=MAX_DAYS).contains(days)),
    }
}

/// `GET /api/console/savings?days=14`: the compression savings per day.
///
/// What: 400 for a `days` outside 1 to 14; 503 when trusty-mpm is missing, in
/// backoff or too old for the tool; 502 when it gave no usable answer.
/// Test: `an_absent_binary_is_unavailable`; `tests/savings_mcp_bridge.rs`.
pub async fn trend_handler(
    State(state): State<AppState>,
    Query(query): Query<TrendQuery>,
) -> Response {
    let Some(days) = parse_days(&query) else {
        return failure(
            StatusCode::BAD_REQUEST,
            "bad_request",
            &format!("`days` must be a whole number from 1 to {MAX_DAYS}"),
        );
    };
    let Some(handle) = mpm_handle(&state) else {
        return map_trend_result(Err(McpHandleError::Absent));
    };
    let args = json!({ "days": days });
    map_trend_result(handle.call_tool_checked(SAVINGS_TREND_TOOL, args).await)
}

/// The tool's answer, or what went wrong in words.
///
/// What: a tool error arrives as plain text in an `Ok`, so an answer without a
/// `days` list is a failure too.
/// Test: `an_answer_that_is_no_trend_is_unavailable`,
/// `an_absent_binary_is_unavailable`, `an_older_tm_keeps_its_hint`.
fn map_trend_result(result: Result<Value, McpHandleError>) -> Response {
    match result {
        Ok(trend) if trend["days"].is_array() => axum::Json(trend).into_response(),
        Err(
            McpHandleError::ToolUnavailable { hint, .. } | McpHandleError::Degraded { hint, .. },
        ) => failure(StatusCode::SERVICE_UNAVAILABLE, "unavailable", &hint),
        Err(McpHandleError::Absent | McpHandleError::Backoff { .. }) => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "trusty-mpm is not reachable, so the savings are not known",
        ),
        other => {
            match other {
                Err(e) => tracing::warn!("savings route: the call failed: {e:#}"),
                Ok(_) => tracing::warn!("savings route: the tool answered with an error"),
            }
            failure(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "trusty-mpm gave no savings answer; check that its daemon runs (`tm doctor`)",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn body(resp: Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("body");
        serde_json::from_slice(&bytes).expect("JSON body")
    }

    #[test]
    fn days_default_to_14_and_stay_in_range() {
        let days = |text: Option<&str>| {
            parse_days(&TrendQuery {
                days: text.map(str::to_string),
            })
        };
        assert_eq!(days(None), Some(14));
        assert_eq!(days(Some("1")), Some(1));
        for bad in ["", "0", "15", "-1", "7.5", "abc"] {
            assert_eq!(days(Some(bad)), None, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn an_absent_binary_is_unavailable() {
        let resp = map_trend_result(Err(McpHandleError::Absent));
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body(resp).await["status"], "unavailable");
    }

    #[tokio::test]
    async fn an_older_tm_keeps_its_hint() {
        let resp = map_trend_result(Err(McpHandleError::ToolUnavailable {
            tool: SAVINGS_TREND_TOOL.to_string(),
            hint: "upgrade the daemon".to_string(),
        }));
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body(resp).await["hint"], "upgrade the daemon");
    }

    #[tokio::test]
    async fn an_answer_that_is_no_trend_is_unavailable() {
        for answer in [
            Ok(json!("open /Users/x/private: denied")),
            Err(McpHandleError::Other(anyhow::anyhow!("/Users/x/private"))),
        ] {
            let resp = map_trend_result(answer);
            assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
            let body = body(resp).await;
            assert_eq!(body["status"], "unavailable");
            assert!(!body.to_string().contains("private"), "{body}");
        }
    }
}
