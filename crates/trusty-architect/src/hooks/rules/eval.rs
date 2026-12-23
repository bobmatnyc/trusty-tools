//! Matching one hook call against a [`RuleSet`] (#12599).
//!
//! Why: the router's decision must not depend on rule kinds being hard-coded;
//! this is the only place a rule's predicates are read.
//! What: [`Call`] is the part of the hook payload rules read; [`evaluate`]
//! walks the rules in file order. The first matching deny ends the walk and
//! wins over every other rule; otherwise the first matching allow, every
//! matching context and every matching run are kept, in order. A predicate
//! that cannot be evaluated (no session name) follows the rule's `on_error`
//! and leaves a note for stderr. The session name is asked for at most
//! once, and only when a rule reaches its `session_name` predicate.
//! #12610: `os` must equal the host OS, and a found
//! `tool_input_unless_regex` stops the rule matching.
//! Test: `tool_regex_session_and_caller_predicates_match`,
//! `the_first_matching_deny_wins`, `the_session_is_resolved_lazily_and_once`,
//! `an_unknown_session_follows_on_error`.

use std::cell::OnceCell;

use serde_json::Value;

use super::{Action, Caller, Event, OnError, Rule, RuleSet};

/// The fields of a hook payload the rules read.
#[derive(Debug, Clone)]
pub struct Call<'a> {
    /// `hook_event_name`.
    pub event: Event,
    /// `tool_name`, when it is a string.
    pub tool: Option<&'a str>,
    /// `tool_input` as compact JSON (`null` when absent).
    pub input: String,
    /// The payload has `agent_id`.
    pub subagent: bool,
    /// `session_name` from the payload, when it is a non-empty string.
    pub session: Option<&'a str>,
    /// #12610: the host OS (`std::env::consts::OS`); a test may set another.
    pub os: &'a str,
}

impl<'a> Call<'a> {
    /// The call `payload` describes for `event`.
    pub fn new(payload: &'a Value, event: Event) -> Self {
        let text = move |k: &str| payload.get(k).and_then(Value::as_str);
        let input = payload.get("tool_input").unwrap_or(&Value::Null);
        Self {
            event,
            tool: text("tool_name"),
            input: serde_json::to_string(input).unwrap_or_default(),
            subagent: payload.get("agent_id").is_some(),
            session: text("session_name").filter(|s| !s.is_empty()),
            os: std::env::consts::OS,
        }
    }
}

/// The rules a call matched.
#[derive(Debug, Default)]
pub struct Verdict<'r> {
    /// The first matching deny; when set, nothing else is kept.
    pub deny: Option<&'r Rule>,
    /// The first matching allow.
    pub allow: Option<&'r Rule>,
    /// Every matching context rule, in order.
    pub context: Vec<&'r Rule>,
    /// Every matching run rule, in order.
    pub run: Vec<&'r Rule>,
    /// One stderr line per rule that could not be evaluated.
    pub notes: Vec<String>,
}

/// Whether `rule` matches `call`; `Err` when a predicate cannot be evaluated.
fn matches(rule: &Rule, call: &Call, session: &dyn Fn() -> Option<String>) -> Result<bool, String> {
    if rule.event != call.event {
        return Ok(false);
    }
    let caller_ok = match rule.when.caller {
        Caller::Any => true,
        Caller::Main => !call.subagent,
        Caller::Subagent => call.subagent,
    };
    if !caller_ok {
        return Ok(false);
    }
    if rule.when.os.as_deref().is_some_and(|want| want != call.os) {
        return Ok(false);
    }
    if let Some(want) = &rule.when.tool
        && call.tool != Some(want.as_str())
    {
        return Ok(false);
    }
    if let Some(p) = &rule.regex
        && !p.search(&call.input)
    {
        return Ok(false);
    }
    if rule.unless.as_ref().is_some_and(|p| p.search(&call.input)) {
        return Ok(false);
    }
    match &rule.when.session_name {
        None => Ok(true),
        Some(want) => match session() {
            Some(s) => Ok(s == *want),
            None => Err("no session name (payload session_name or $TMUX)".to_owned()),
        },
    }
}

/// Why: the router's single decision step (module doc).
/// What: see the module doc; `tmux_session` is the fallback when the
/// payload names no session, called at most once.
/// Test: the module's tests.
pub fn evaluate<'r>(
    set: &'r RuleSet,
    call: &Call,
    tmux_session: &dyn Fn() -> Option<String>,
) -> Verdict<'r> {
    let cell: OnceCell<Option<String>> = OnceCell::new();
    let session = || {
        cell.get_or_init(|| call.session.map(str::to_owned).or_else(tmux_session))
            .clone()
    };
    let mut v = Verdict::default();
    for rule in &set.rules {
        let hit = match matches(rule, call, &session) {
            Ok(hit) => hit,
            Err(why) => {
                let closed = rule.on_error == OnError::FailClosed;
                let policy = if closed {
                    "fail_closed: matched"
                } else {
                    "fail_open: skipped"
                };
                v.notes
                    .push(format!("hook-rules: {}: {why}; {policy}", rule.id));
                closed
            }
        };
        if !hit {
            continue;
        }
        match rule.action {
            Action::Deny => {
                return Verdict {
                    deny: Some(rule),
                    notes: v.notes,
                    ..Verdict::default()
                };
            }
            Action::Allow if v.allow.is_none() => v.allow = Some(rule),
            Action::Allow => {}
            Action::Context => v.context.push(rule),
            Action::Run => v.run.push(rule),
        }
    }
    v
}
