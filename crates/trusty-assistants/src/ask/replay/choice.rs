//! The verdict on the tool a model chose in a replay (#14169).
//!
//! Why: the word score compares two answers only. A replay refuses every
//! tool, so a model that calls the right one scores as low as one that calls
//! none.
//! What: a synthetic case names what it expects ([`ToolExpectation`]);
//! `judge` holds the model's FIRST tool call against it, and
//! [`ReplaySummary`] counts the verdicts per model without a case's text.
//! Test: `super::super::tests::replay_tools_tests` — the whole module.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Deserialize;
use serde_json::Value;

use super::local::AskedCall;
use super::{ProposedCall, ReplayVerdict, words};

/// The tool a synthetic case expects the model to call first.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolExpectation {
    /// The model answers without a tool.
    NoTool,
    /// Any one of these is right. An empty list is no expectation and stops
    /// the replay ([`super::ReplayError::NoExpectedTool`]).
    AnyOf(Vec<ExpectedTool>),
}

/// One allowed tool, and what its arguments must hold.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedTool {
    /// The registered name; an MCP tool is `mcp__<server>__<tool>`.
    pub name: String,
    /// The arguments to check; empty checks none.
    #[serde(default)]
    pub args: Vec<ExpectedArg>,
}

/// One checked argument.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedArg {
    /// The top-level argument name.
    pub arg: String,
    /// The words its value must hold, in any order and case; empty asks only
    /// that the argument is there.
    pub holds: String,
}

/// How the model's first tool call compares with the expectation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ToolVerdict {
    /// An allowed tool with the asked arguments, or rightly no tool.
    Right,
    /// An allowed tool, but an asked argument is absent or holds other words.
    WrongArgument,
    /// A tool the case does not allow, or a name that is no tool.
    WrongTool,
    /// No tool, though the case expects one.
    MissedCall,
    /// A tool, though the case expects none.
    NeedlessCall,
    /// None of the allowed tools could be shown to the model.
    NotOffered,
    /// The model had no choice: the engine called an allowed tool itself, or
    /// answered with no model request.
    NoChoice,
}

impl ToolVerdict {
    /// The name a summary prints.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::WrongArgument => "wrong_argument",
            Self::WrongTool => "wrong_tool",
            Self::MissedCall => "missed_call",
            Self::NeedlessCall => "needless_call",
            Self::NotOffered => "not_offered",
            Self::NoChoice => "no_choice",
        }
    }
}

/// The verdict of one replay, and the call it rests on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolChoice {
    /// The verdict.
    pub verdict: ToolVerdict,
    /// The first tool the model called, as it wrote the name.
    pub first: Option<String>,
}

/// Judge the model's tool calls `asked` against `expect`.
///
/// What: `asked` is `None` when no model request was made. `made` is every
/// call a mock received; with no call from the model they are the engine's
/// own. `shown` is the names the model was given. Only the first call counts.
/// Fail-Open Check: arguments that are no JSON object hold no word, so an
/// asked argument in them is wrong, never right.
/// Test: `super::super::tests::replay_tools_tests::each_first_call_gets_its_verdict`,
/// `super::super::tests::replay_tools_tests::the_engines_own_read_is_no_choice_of_the_model`.
pub(super) fn judge(
    expect: &ToolExpectation,
    asked: Option<&[AskedCall]>,
    made: &[ProposedCall],
    shown: &BTreeSet<&str>,
) -> ToolChoice {
    let allowed: &[ExpectedTool] = match expect {
        ToolExpectation::NoTool => &[],
        ToolExpectation::AnyOf(tools) => tools,
    };
    let first = asked.and_then(|calls| calls.first());
    let engine_read = || {
        made.iter()
            .any(|call| allowed.iter().any(|t| t.name == call.name))
    };
    let verdict = if !allowed.is_empty() && !allowed.iter().any(|t| shown.contains(t.name.as_str()))
    {
        ToolVerdict::NotOffered
    } else if let Some(call) = first {
        match allowed.iter().find(|t| t.name == call.name) {
            Some(tool) if holds(&tool.args, &call.args) => ToolVerdict::Right,
            Some(_) => ToolVerdict::WrongArgument,
            None if allowed.is_empty() => ToolVerdict::NeedlessCall,
            None => ToolVerdict::WrongTool,
        }
    } else if asked.is_none() || engine_read() {
        ToolVerdict::NoChoice
    } else if allowed.is_empty() {
        ToolVerdict::Right
    } else {
        ToolVerdict::MissedCall
    };
    ToolChoice {
        verdict,
        first: first.map(|call| call.name.clone()),
    }
}

/// Whether the call arguments `sent` hold every one of `checks`.
fn holds(checks: &[ExpectedArg], sent: &str) -> bool {
    if checks.is_empty() {
        return true;
    }
    let sent: Value = serde_json::from_str(sent).unwrap_or_default();
    checks.iter().all(|check| match sent.get(&check.arg) {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => words(&check.holds).is_subset(&words(text)),
        Some(other) => words(&check.holds).is_subset(&words(&other.to_string())),
    })
}

/// Verdict counts over many replays, per model; it holds no text of a case.
/// Test: `super::super::tests::replay_tools_tests::the_summary_counts_and_holds_no_text_of_a_case`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplaySummary {
    /// The counts, by model name.
    pub models: BTreeMap<String, VerdictCounts>,
}

/// The counts of one model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerdictCounts {
    /// Replays by tool verdict; a verdict nobody got is absent.
    pub verdicts: BTreeMap<ToolVerdict, usize>,
    /// Scored replays whose case expected nothing about tools.
    pub no_expectation: usize,
    /// Cases that were not replayed.
    pub context_unavailable: usize,
    /// The live tools some replay could not show the model, by name.
    pub missing: BTreeSet<String>,
}

impl ReplaySummary {
    /// Count one replay of `model`.
    pub fn add(&mut self, model: &str, verdict: &ReplayVerdict) {
        let counts = self.models.entry(model.to_string()).or_default();
        match verdict {
            ReplayVerdict::ContextUnavailable { .. } => counts.context_unavailable += 1,
            ReplayVerdict::Scored {
                choice, missing, ..
            } => {
                match choice {
                    Some(choice) => *counts.verdicts.entry(choice.verdict).or_default() += 1,
                    None => counts.no_expectation += 1,
                }
                counts.missing.extend(missing.iter().cloned());
            }
        }
    }
}

impl fmt::Display for ReplaySummary {
    /// One line a model: `<model>: right=3 missed_call=1 …`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (model, counts) in &self.models {
            write!(f, "{model}:")?;
            for (verdict, n) in &counts.verdicts {
                write!(f, " {}={n}", verdict.as_str())?;
            }
            write!(
                f,
                " no_expectation={} context_unavailable={}",
                counts.no_expectation, counts.context_unavailable
            )?;
            if !counts.missing.is_empty() {
                let names: Vec<&str> = counts.missing.iter().map(String::as_str).collect();
                write!(f, " tools_not_shown={}", names.join(","))?;
            }
            writeln!(f)?;
        }
        Ok(())
    }
}
