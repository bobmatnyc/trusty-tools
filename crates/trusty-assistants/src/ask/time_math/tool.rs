//! `arrival_time`: the model-callable arrival calculation (#13994, #14017).
//!
//! Why: #13994 — the model must never do arrival or lateness arithmetic
//! itself, including for a phrasing the owner-text matcher does not catch.
//! #14017: the tool gives no computed value, and any clock the model writes
//! is checked against the calculation.
//! What: [`ArrivalTimeTool`] reads `leave`, `travel_minutes`, `appointment`
//! and the optional `leave_day` and `appointment_day`, runs
//! [`super::arrival`], and answers JSON holding the `inputs` it was given and
//! the slots (`{{ARRIVAL}}`, `{{ETA}}`, `{{MARGIN}}`, `{{VERDICT}}`,
//! `{{ARRIVAL_DRAFT}}`) the engine fills when the reply is shown. The engine
//! recomputes the result from `inputs` ([`super::turn::recorded_arrival`]).
//! Missing, malformed or ambiguous input is a tool error naming the problem;
//! nothing is defaulted except an absent day hint, which is day 0. No I/O.
//! Test: `super::super::tests::time_math` — the tool tests there.

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::arrival;

/// The tool's registered name.
pub(crate) const ARRIVAL_TIME_TOOL_NAME: &str = "arrival_time";

/// The `arrival_time` tool. Holds no state.
/// Test: `super::super::tests::time_math::the_tool_returns_slots_and_echoes_its_inputs`.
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

/// The note the tool result carries, telling the model how to use the slots.
pub(crate) const SLOT_NOTE: &str = "The engine computed the arrival and fills these slots \
                                    when the reply is shown. Write the slots exactly as given; \
                                    never write a clock time, a margin or an on-time or late \
                                    verdict yourself.";

/// The arrival one call's `args` compute, or the error text the model sees.
/// #14017: the one reading of the arguments, shared by the tool and the
/// engine's read-back of its record ([`super::turn::recorded_arrival`]).
pub(crate) fn computed(args: &Value) -> Result<super::Arrival, String> {
    let leave = text_arg(args, "leave")?;
    let appointment = text_arg(args, "appointment")?;
    let travel = int_arg(args, "travel_minutes", None)?;
    // #13994: an absent day hint is day 0 (today), as the schema states.
    let leave_day = int_arg(args, "leave_day", Some(0))?;
    let appointment_day = int_arg(args, "appointment_day", Some(0))?;
    arrival(leave, travel, appointment, leave_day, appointment_day).map_err(|e| e.to_string())
}

/// The JSON result for one call, or the error text the model sees.
/// #14017: the result holds the slots and, as `inputs`, the model's own
/// arguments exactly as sent, so the engine can recompute the result from
/// the call record; no value the engine computed or formatted is in it.
fn run(args: &Value) -> Result<Value, String> {
    let result = computed(args)?;
    tracing::debug!(verdict = %result.verdict(), "ask: arrival_time");
    Ok(json!({
        "inputs": args,
        "arrival_line": "{{ARRIVAL}}",
        "arrival": "{{ETA}}",
        "margin": "{{MARGIN}}",
        "verdict": "{{VERDICT}}",
        "draft_sentence": "{{ARRIVAL_DRAFT}}",
        "note": SLOT_NOTE,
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
                                or h:MM am/pm, both written the same way. The result is slots \
                                the engine fills when the reply is shown; write them as given. \
                                Pure calculation, no side effects.",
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

    /// Why: #13994 — the model gets the result or a typed refusal it must
    /// relay, never a silently defaulted answer; #14017: as slots only.
    /// What: [`run`] over `args`; the JSON result as text, or a recoverable
    /// tool error. Logs the verdict only.
    /// Test: `super::super::tests::time_math::the_tool_returns_slots_and_echoes_its_inputs`,
    /// `super::super::tests::time_math::malformed_or_ambiguous_tool_input_is_a_typed_error`.
    async fn execute(&self, args: Value) -> ToolResult {
        match run(&args) {
            Ok(result) => ToolResult::ok(result.to_string()),
            Err(message) => ToolResult::err(message),
        }
    }
}
