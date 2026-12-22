//! The tool arguments of an arrival turn, checked before dispatch (#14017).
//!
//! Why: #14017 criterion 3 — a time the calculation did not produce must be
//! withheld before any action, so a draft, a send or a write cannot carry
//! one even when the reply text is gated.
//! What: [`guarded`] wraps every tool of a registry. A read-class tool
//! ([`is_read_class`]) and every tool on a turn with no time basis pass
//! through unchanged (ruling 6). Any other tool, an unknown one included, has
//! its string arguments checked: a clock or a verdict term outside a slot, or
//! a slot the turn cannot fill in a draft (the owner's own clocks are barred,
//! ruling 5), refuses the call with an error naming the slot to use; the
//! inner tool is never called. Otherwise the slots are filled and the call
//! goes through.
//! Test: `super::super::tests::time_math_gate` — the tool-path tests there.

use std::sync::Arc;

use async_trait::async_trait;
use regex::Captures;
use serde_json::{Map, Value};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::super::about_me::is_read_class;
use super::super::config::AskKind;
use super::super::live_state::ToolCalls;
use super::super::owner_turns::AskOrigin;
use super::gate::{SLOT, TERMS};
use super::turn::{Basis, TurnTime, clock_spans};
use crate::ask::AskEngine;

/// What the model writes instead of a clock time.
const USE_TIME_SLOTS: &str = "Write {{ETA}} or {{ARRIVAL_DRAFT}} instead; the engine fills it.";

/// What the model writes instead of a margin or verdict.
const USE_VERDICT_SLOTS: &str =
    "Write {{MARGIN}}, {{VERDICT}} or {{ARRIVAL_DRAFT}} instead; the engine fills it.";

/// The turn a guarded tool reads its time basis from.
struct Scope {
    kind: AskKind,
    origin: Option<AskOrigin>,
    question: String,
    calls: ToolCalls,
}

/// One registered tool whose arguments are checked on an arrival turn.
struct GuardedTool {
    name: String,
    schema: Value,
    inner: Arc<ToolRegistry>,
    read: bool,
    scope: Arc<Scope>,
}

#[async_trait]
impl ToolExecutor for GuardedTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    async fn execute(&self, args: Value) -> ToolResult {
        if self.read {
            return self.inner.dispatch(&self.name, args).await;
        }
        let s = &self.scope;
        let time = TurnTime::of(s.kind, s.origin, &s.question, &s.calls.snapshot());
        if !time.is_active() {
            return self.inner.dispatch(&self.name, args).await;
        }
        match checked(args, &time) {
            Ok(args) => self.inner.dispatch(&self.name, args).await,
            Err(message) => {
                tracing::warn!(tool = %self.name, "ask: tool call refused: a time not from the arrival calculation");
                ToolResult::err(message)
            }
        }
    }
}

/// `value` with every string checked by [`checked_text`]; keys are kept.
fn checked(value: Value, time: &TurnTime) -> Result<Value, String> {
    Ok(match value {
        Value::String(text) => Value::String(checked_text(&text, time)?),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| checked(v, time))
                .collect::<Result<Vec<Value>, String>>()?,
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| checked(v, time).map(|v| (k, v)))
                .collect::<Result<Map<String, Value>, String>>()?,
        ),
        other => other,
    })
}

/// `text` with its slots filled, or the refusal the model sees.
fn checked_text(text: &str, time: &TurnTime) -> Result<String, String> {
    let bare = SLOT.replace_all(text, " ").into_owned();
    if let Some(span) = clock_spans(&bare).into_iter().next() {
        return Err(format!(
            "Refused before dispatch: the clock time `{}` did not come from the arrival \
             calculation. {USE_TIME_SLOTS}",
            &bare[span]
        ));
    }
    if let Some(m) = TERMS.find(&bare) {
        return Err(format!(
            "Refused before dispatch: `{}` states an arrival margin or verdict the calculation \
             did not supply. {USE_VERDICT_SLOTS}",
            m.as_str()
        ));
    }
    let mut missing: Option<String> = None;
    let filled = SLOT.replace_all(text, |c: &Captures<'_>| {
        time.slot_value(&c[1], true).unwrap_or_else(|| {
            missing.get_or_insert_with(|| c[1].to_string());
            String::new()
        })
    });
    let Some(name) = missing else {
        return Ok(filled.into_owned());
    };
    let slot = ["{{", name.as_str(), "}}"].concat();
    let why = match time.basis() {
        Some(Basis::Unclear(why)) => format!("the arrival was not computed: {why}"),
        _ => "the owner's own times are barred in drafts and tool arguments".to_string(),
    };
    Err(format!(
        "Refused before dispatch: `{slot}` cannot go in a tool argument on this turn; {why}. \
         {USE_TIME_SLOTS}"
    ))
}

/// `registry` with every tool wrapped by the arrival guard for the turn
/// asking `question`, reading the turn's `calls` at each call.
/// Test: `super::super::tests::time_math_gate::a_write_tool_call_with_a_literal_clock_is_refused_before_dispatch`,
/// `super::super::tests::time_math_gate::a_read_tool_call_passes_unchanged`.
pub(crate) fn guarded(
    registry: ToolRegistry,
    kind: AskKind,
    origin: Option<AskOrigin>,
    question: &str,
    calls: ToolCalls,
) -> ToolRegistry {
    let inner = Arc::new(registry);
    let scope = Arc::new(Scope {
        kind,
        origin,
        question: question.to_string(),
        calls,
    });
    let mut out = ToolRegistry::new();
    for schema in inner.schemas() {
        let Some(name) = schema["function"]["name"].as_str().map(str::to_string) else {
            tracing::warn!(%schema, "ask: a tool schema has no function name; not registered");
            continue;
        };
        out.register(Arc::new(GuardedTool {
            read: is_read_class(&name),
            name,
            schema,
            inner: Arc::clone(&inner),
            scope: Arc::clone(&scope),
        }));
    }
    out
}

impl AskEngine {
    /// [`guarded`] over `registry` for this engine's kind and origin (#14017).
    /// Test: `super::super::tests::time_math_gate::a_refused_write_saves_nothing`.
    pub(crate) fn arrival_guarded(
        &self,
        registry: ToolRegistry,
        question: &str,
        calls: &ToolCalls,
    ) -> ToolRegistry {
        guarded(registry, self.kind, self.origin, question, calls.clone())
    }
}
