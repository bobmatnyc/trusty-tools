//! `arrival_time`: the model-callable arrival calculation (#13994).
//!
//! Why: #13994 criterion 1 — the model must never do arrival or lateness
//! arithmetic itself, including for a phrasing the fact-block matcher does
//! not catch; the shared rules tell it to call this tool instead.
//! What: [`ArrivalTimeTool`] reads `leave`, `travel_minutes`, `appointment`
//! and the optional `leave_day` and `appointment_day`, runs
//! [`super::arrival`] and answers JSON with `arrival`, `margin_minutes`,
//! `verdict` (`on_time`, `late` or `early`) and a `summary` line. Missing,
//! malformed or ambiguous input is a tool error naming the problem; nothing
//! is defaulted except an absent day hint, which is day 0. No I/O.
//! Test: `super::super::tests::time_math` — the tool tests there.

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::arrival;

/// The tool's registered name.
pub(crate) const ARRIVAL_TIME_TOOL_NAME: &str = "arrival_time";

/// The `arrival_time` tool. Holds no state.
/// Test: `super::super::tests::time_math::the_tool_returns_arrival_margin_and_verdict`.
#[derive(Debug, Default)]
pub(crate) struct ArrivalTimeTool;

/// The string argument `key`, or an error naming it.
fn text_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("arrival_time needs `{key}` as a clock time string"))
}

/// The whole-number argument `key`: `default` when absent, an error when
/// present but not a whole number.
fn int_arg(args: &Value, key: &str, default: Option<i64>) -> Result<i64, String> {
    match args.get(key) {
        None | Some(Value::Null) => {
            default.ok_or_else(|| format!("arrival_time needs `{key}` as a whole number"))
        }
        Some(v) => v
            .as_i64()
            .ok_or_else(|| format!("arrival_time needs `{key}` as a whole number")),
    }
}

/// The JSON result for one call, or the error text the model sees.
fn run(args: &Value) -> Result<Value, String> {
    let leave = text_arg(args, "leave")?;
    let appointment = text_arg(args, "appointment")?;
    let travel = int_arg(args, "travel_minutes", None)?;
    // #13994: an absent day hint is day 0 (today), as the schema states.
    let leave_day = int_arg(args, "leave_day", Some(0))?;
    let appointment_day = int_arg(args, "appointment_day", Some(0))?;
    let result = arrival(leave, travel, appointment, leave_day, appointment_day)
        .map_err(|e| e.to_string())?;
    let summary = format!("Arrives at {}, {}.", result.eta, result.margin_text());
    Ok(json!({
        "arrival": result.eta,
        "margin_minutes": result.margin,
        "verdict": result.verdict(),
        "summary": summary,
    }))
}

#[async_trait]
impl ToolExecutor for ArrivalTimeTool {
    fn name(&self) -> &str {
        ARRIVAL_TIME_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": ARRIVAL_TIME_TOOL_NAME,
                "description": "Compute an arrival time and whether it is early, on time or \
                                late. Use it for every arrival, lateness or margin question; \
                                never do this arithmetic yourself. Times are HH:MM (24-hour) \
                                or h:MM am/pm, both written the same way; the arrival comes \
                                back in that form. Pure calculation, no side effects.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "leave": {
                            "type": "string",
                            "description": "When travel starts: the departure time, or the \
                                            time a train or shuttle arrives before a walk."
                        },
                        "travel_minutes": {
                            "type": "integer",
                            "description": "Travel time in whole minutes, 0 to 1439."
                        },
                        "appointment": {
                            "type": "string",
                            "description": "The time the person must be there."
                        },
                        "leave_day": {
                            "type": "integer",
                            "description": "Day of `leave`: 0 today (default), 1 tomorrow."
                        },
                        "appointment_day": {
                            "type": "integer",
                            "description": "Day of `appointment`: 0 today (default), 1 \
                                            tomorrow. Same day as `leave` adds no day."
                        }
                    },
                    "required": ["leave", "travel_minutes", "appointment"]
                }
            }
        })
    }

    /// Why: #13994 — the model gets the computed arrival, margin and verdict,
    /// or a typed refusal it must relay, never a silently defaulted answer.
    /// What: [`run`] over `args`; the JSON result as text, or a recoverable
    /// tool error. Logs the verdict only.
    /// Test: `super::super::tests::time_math::the_tool_returns_arrival_margin_and_verdict`,
    /// `super::super::tests::time_math::malformed_or_ambiguous_tool_input_is_a_typed_error`.
    async fn execute(&self, args: Value) -> ToolResult {
        match run(&args) {
            Ok(result) => {
                tracing::debug!(verdict = %result["verdict"], "ask: arrival_time");
                ToolResult::ok(result.to_string())
            }
            Err(message) => ToolResult::err(message),
        }
    }
}
