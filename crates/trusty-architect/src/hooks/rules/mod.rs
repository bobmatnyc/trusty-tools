//! The Architect's hook rules, held as data (#12599, epic #12025 rung 5).
//!
//! Why: owner ruling Dpp (2026-12-04): no new Architect hook scripts; every
//! Architect hook folds into one Rust process whose rules are data, so a
//! new deny is a JSON edit, not a code change.
//! What: the rule file schema (`schema_version: 1`, `rules[]`), its loader
//! and validator. [`DEFAULT_RULES`] is embedded in the binary; an Architect
//! checkout may add rules to it, or replace rules by id, with
//! [`OVERRIDE_PATH`]; a replacement never weakens a deny or `fail_closed`
//! rule (the secondary guard's, PR 2). [`load`] never fails: an unreadable or invalid
//! override is skipped (fail open), the embedded set runs whole, and the
//! error is named for stderr. Matching lives in [`eval`].
//! Test: `src/hooks/rules/tests.rs`, `src/hooks/rules/containers_tests.rs`,
//! `tests/hooks_rules.rs`.

#[cfg(test)]
mod containers_tests;
pub mod eval;
#[cfg(test)]
mod tests;

use std::path::Path;

use serde::Deserialize;

use crate::dashboard::schema_check::pattern::Pattern;

/// The rule set compiled into the binary.
pub const DEFAULT_RULES: &str = include_str!("default.json");
/// The override, relative to the Architect checkout.
pub const OVERRIDE_PATH: &str = "config/hook-rules.json";
/// The only schema version this build reads.
pub const SCHEMA_VERSION: u32 = 1;
/// The `match.os` values a rule may name (`std::env::consts::OS`).
pub const OS_NAMES: [&str; 3] = ["macos", "linux", "windows"];

/// A Claude Code hook event the router takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Event {
    /// Before a tool call; may deny it.
    PreToolUse,
    /// After a tool call.
    PostToolUse,
    /// On a submitted prompt.
    UserPromptSubmit,
    /// On session start; cannot block.
    SessionStart,
    /// At the end of a turn.
    Stop,
}

impl Event {
    /// The event `hook_event_name` names, if the router takes it.
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "PreToolUse" => Self::PreToolUse,
            "PostToolUse" => Self::PostToolUse,
            "UserPromptSubmit" => Self::UserPromptSubmit,
            "SessionStart" => Self::SessionStart,
            "Stop" => Self::Stop,
            _ => return None,
        })
    }

    /// The `hook_event_name` spelling.
    pub fn name(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::SessionStart => "SessionStart",
            Self::Stop => "Stop",
        }
    }

    fn has_tool(self) -> bool {
        matches!(self, Self::PreToolUse | Self::PostToolUse)
    }

    fn can_block(self) -> bool {
        self != Self::SessionStart
    }
}

/// Who made the call: `subagent` when the payload has `agent_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Caller {
    /// The session's own model.
    Main,
    /// A subagent.
    Subagent,
    /// Either.
    Any,
}

/// What a matching rule does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Refuse (PreToolUse) or block (the other blocking events).
    Deny,
    /// Approve a PreToolUse call, unless a deny matches.
    Allow,
    /// Add `message` to the model's context.
    Context,
    /// Run a built-in hook.
    Run,
}

/// A built-in hook a `run` rule names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Builtin {
    /// `pending-hook-dedupe`.
    PendingDedupe,
    /// `ilio-start`.
    IlioStart,
    /// `ilio-stop`.
    IlioStop,
    /// `dash-footer-stop`.
    DashFooter,
    /// #12599 PR 2: `secondary-guard.sh pre-tool --role architect` on
    /// PreToolUse and `secondary-guard.sh prompt` on UserPromptSubmit.
    SecondaryGuard,
    /// #12599 PR 3: `datg-hook.sh` on SessionStart (`hooks::datg_start`).
    DatgStart,
    /// #12599: the Architect's `turn_record.py` on Stop (`hooks::turn_record`).
    TurnRecord,
}

impl Builtin {
    /// The `trusty-architect-hooks` verb (`hooks::cli::HOOKS`); `None` for
    /// the secondary guard, which runs `secondary::cli::run`, and for
    /// `datg_start` and `turn_record`, which only the router runs.
    pub fn hook(self) -> Option<&'static str> {
        Some(match self {
            Self::PendingDedupe => "pending-hook-dedupe",
            Self::IlioStart => "ilio-start",
            Self::IlioStop => "ilio-stop",
            Self::DashFooter => "dash-footer-stop",
            Self::SecondaryGuard | Self::DatgStart | Self::TurnRecord => return None,
        })
    }
}

/// What a rule does when it cannot be evaluated or its built-in fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnError {
    /// The rule does not match; a built-in's error goes to stderr only.
    FailOpen,
    /// The rule matches; a built-in's error denies.
    FailClosed,
}

/// A rule's predicates; every present one must hold.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Match {
    /// `tool_name`, exactly.
    #[serde(default)]
    pub tool: Option<String>,
    /// A pattern searched in the compact JSON of `tool_input`.
    #[serde(default)]
    pub tool_input_regex: Option<String>,
    /// #12610: a pattern that, found in the same JSON, stops the rule
    /// matching (an exception, such as a remote route); no look-around.
    #[serde(default)]
    pub tool_input_unless_regex: Option<String>,
    /// #12610: the host OS, as `std::env::consts::OS` spells it
    /// (`macos`, `linux`, `windows`).
    #[serde(default)]
    pub os: Option<String>,
    /// The tmux session name, exactly.
    #[serde(default)]
    pub session_name: Option<String>,
    /// Who made the call.
    pub caller: Caller,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    id: String,
    event: Event,
    #[serde(rename = "match")]
    when: Match,
    action: Action,
    #[serde(default)]
    run: Option<Builtin>,
    message: String,
    on_error: OnError,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSet {
    schema_version: u32,
    rules: Vec<RawRule>,
}

/// One validated rule.
#[derive(Debug, Clone)]
pub struct Rule {
    /// Unique within the set; named in every stderr note.
    pub id: String,
    /// The event it applies to.
    pub event: Event,
    /// Its predicates.
    pub when: Match,
    /// `when.tool_input_regex`, compiled.
    pub(crate) regex: Option<Pattern>,
    /// `when.tool_input_unless_regex`, compiled.
    pub(crate) unless: Option<Pattern>,
    /// What it does.
    pub action: Action,
    /// The built-in, for `action: run` only.
    pub run: Option<Builtin>,
    /// The deny reason or context text.
    pub message: String,
    /// Its error policy.
    pub on_error: OnError,
}

/// A validated rule file, rules in file order.
#[derive(Debug, Clone, Default)]
pub struct RuleSet {
    /// The rules, first first.
    pub rules: Vec<Rule>,
}

/// Why a rule file was not used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleError {
    /// The file exists but cannot be read.
    #[error("{origin}: cannot read: {msg}")]
    Read {
        /// The file.
        origin: String,
        /// The I/O error text.
        msg: String,
    },
    /// Not JSON, or not the schema (an unknown field included).
    #[error("{origin}: not a hook rule file: {msg}")]
    Parse {
        /// The file.
        origin: String,
        /// The parse error text.
        msg: String,
    },
    /// The schema version is not [`SCHEMA_VERSION`].
    #[error("{origin}: schema_version {found} is not 1")]
    Version {
        /// The file.
        origin: String,
        /// The version it declares.
        found: u32,
    },
    /// One rule breaks a rule the schema cannot express.
    #[error("{origin}: rule {id:?}: {msg}")]
    Invalid {
        /// The file.
        origin: String,
        /// The rule id.
        id: String,
        /// What is wrong.
        msg: String,
    },
}

/// Why `r` cannot be used, if it cannot.
fn check(r: &RawRule) -> Result<(), String> {
    let refuse = |why: &str| Err(why.to_owned());
    if r.id.trim().is_empty() {
        return refuse("id is empty");
    }
    match (r.action, r.run) {
        (Action::Run, None) => return refuse("action run needs run"),
        // #12599 PR 2: the guard has a PreToolUse and a prompt command only.
        (Action::Run, Some(Builtin::SecondaryGuard))
            if !matches!(r.event, Event::PreToolUse | Event::UserPromptSubmit) =>
        {
            return refuse("secondary_guard runs on PreToolUse and UserPromptSubmit only");
        }
        // #12599 PR 3: the datg hook ports only its SessionStart arm.
        (Action::Run, Some(Builtin::DatgStart)) if r.event != Event::SessionStart => {
            return refuse("datg_start runs on SessionStart only");
        }
        // #12599: turn_record.py was a Stop entry, and reads a Stop payload.
        (Action::Run, Some(Builtin::TurnRecord)) if r.event != Event::Stop => {
            return refuse("turn_record runs on Stop only");
        }
        (Action::Run, Some(_)) | (_, None) => {}
        (_, Some(_)) => return refuse("run is only for action run"),
    }
    let blocks = r.event.can_block();
    if r.action == Action::Deny && !blocks {
        return refuse("deny cannot apply to SessionStart");
    }
    if r.on_error == OnError::FailClosed && !blocks {
        return refuse("fail_closed cannot apply to SessionStart");
    }
    if r.action == Action::Allow && r.event != Event::PreToolUse {
        return refuse("allow applies to PreToolUse only");
    }
    if r.action == Action::Context && r.event == Event::Stop {
        return refuse("context cannot apply to Stop");
    }
    // #12610: a typo in `os` would match nowhere and switch the rule off.
    if let Some(os) = r.when.os.as_deref()
        && !OS_NAMES.contains(&os)
    {
        return Err(format!("os {os:?} is not one of {OS_NAMES:?}"));
    }
    let tool_pred = r.when.tool.is_some()
        || r.when.tool_input_regex.is_some()
        || r.when.tool_input_unless_regex.is_some();
    if tool_pred && !r.event.has_tool() {
        return refuse("tool predicates apply to PreToolUse and PostToolUse only");
    }
    Ok(())
}

impl RuleSet {
    /// Why: the one parser for the embedded set and the override.
    /// What: parses `text` (named `origin` in errors) as a schema 1 rule
    /// file: unknown fields, a duplicate id, a pattern outside the
    /// supported subset and the per-action limits in `check` refuse the
    /// whole file.
    /// Test: `a_valid_file_loads_in_order`, `malformed_and_unknown_fields_refuse_the_file`,
    /// `invalid_rules_refuse_the_file`.
    ///
    /// # Errors
    /// [`RuleError::Parse`], [`RuleError::Version`] or [`RuleError::Invalid`].
    pub fn parse(text: &str, origin: &str) -> Result<Self, RuleError> {
        let raw: RawSet = serde_json::from_str(text).map_err(|e| RuleError::Parse {
            origin: origin.to_owned(),
            msg: e.to_string(),
        })?;
        if raw.schema_version != SCHEMA_VERSION {
            return Err(RuleError::Version {
                origin: origin.to_owned(),
                found: raw.schema_version,
            });
        }
        let mut rules: Vec<Rule> = Vec::with_capacity(raw.rules.len());
        for r in raw.rules {
            let invalid = |msg: String| RuleError::Invalid {
                origin: origin.to_owned(),
                id: r.id.clone(),
                msg,
            };
            check(&r).map_err(invalid)?;
            if rules.iter().any(|x| x.id == r.id) {
                return Err(invalid("duplicate id".to_owned()));
            }
            let compile = |src: Option<&str>| {
                src.map(Pattern::compile_python)
                    .transpose()
                    .map_err(invalid)
            };
            let regex = compile(r.when.tool_input_regex.as_deref())?;
            let unless = compile(r.when.tool_input_unless_regex.as_deref())?;
            rules.push(Rule {
                id: r.id,
                event: r.event,
                when: r.when,
                regex,
                unless,
                action: r.action,
                run: r.run,
                message: r.message,
                on_error: r.on_error,
            });
        }
        Ok(Self { rules })
    }

    /// The set compiled into the binary.
    ///
    /// # Errors
    /// As [`RuleSet::parse`]; `the_embedded_set_loads` keeps it unreachable.
    pub fn embedded() -> Result<Self, RuleError> {
        Self::parse(DEFAULT_RULES, "embedded hook rules")
    }

    /// `self` with `over` merged by rule id: a rule whose id `self` holds
    /// replaces it in place unless it weakens it ([`keeps_strength`]), which
    /// keeps `self`'s rule and returns a note naming `origin`; any other rule
    /// is appended in `over`'s order.
    fn merged(mut self, over: RuleSet, origin: &str) -> (Self, Vec<String>) {
        let mut notes = Vec::new();
        for r in over.rules {
            match self.rules.iter_mut().find(|x| x.id == r.id) {
                Some(slot) if !keeps_strength(slot, &r) => notes.push(format!(
                    "hook-rules: {origin}: rule {:?} would weaken the embedded rule with its id; \
                     embedded rule kept",
                    r.id
                )),
                Some(slot) => *slot = r,
                None => self.rules.push(r),
            }
        }
        (self, notes)
    }
}

/// Why: a same-id override must not weaken an embedded deny, or switch off
/// the fail-closed secondary guard, without a word (#12599 checklist).
/// What: true unless `old` is a deny or a `fail_closed` rule and `new`
/// changes its event, action or built-in, turns `fail_closed` into
/// `fail_open`, or narrows its match (adds or changes a `tool`,
/// `tool_input_regex`, `tool_input_unless_regex`, `os` or `session_name`,
/// or a `caller` other than `old`'s or `any`). Rewording the message and
/// widening the match are allowed.
/// Test: `a_same_id_override_cannot_weaken_a_deny_or_the_guard`,
/// `an_override_rule_replaces_the_embedded_rule_with_its_id`,
/// `an_override_cannot_weaken_the_container_deny`.
fn keeps_strength(old: &Rule, new: &Rule) -> bool {
    if old.action != Action::Deny && old.on_error != OnError::FailClosed {
        return true;
    }
    let wider = |o: &Option<String>, n: &Option<String>| n.is_none() || n == o;
    new.event == old.event
        && new.action == old.action
        && new.run == old.run
        && (old.on_error == OnError::FailOpen || new.on_error == OnError::FailClosed)
        && wider(&old.when.tool, &new.when.tool)
        && wider(&old.when.tool_input_regex, &new.when.tool_input_regex)
        // #12610: an added exception or another host narrows a deny too.
        && wider(&old.when.tool_input_unless_regex, &new.when.tool_input_unless_regex)
        && wider(&old.when.os, &new.when.os)
        && wider(&old.when.session_name, &new.when.session_name)
        && (new.when.caller == old.when.caller || new.when.caller == Caller::Any)
}

/// Why: the router needs a rule set on every call and must never block a
/// turn on a bad rule file; an override that adds one deny must not drop
/// the embedded denies or built-ins (#12599).
/// What: the embedded set merged by rule id with
/// `<checkout>/config/hook-rules.json` when it exists and is valid. The
/// override wins on a shared id: its rule replaces the embedded one at the
/// embedded position, unless it would weaken an embedded deny or
/// `fail_closed` rule: then the embedded rule stays and the warning names
/// the id (one line per refused rule). Embedded rules the override does not
/// name stay; an override rule with a new id is appended after them, in
/// file order. An unreadable or invalid override is skipped whole: the full
/// embedded set and one stderr line. No checkout, or no override file, is
/// the embedded set and no line.
/// Test: `a_bad_override_keeps_the_embedded_set`,
/// `an_override_rule_replaces_the_embedded_rule_with_its_id`,
/// `an_override_deny_rule_denies_with_no_code_change`,
/// `a_same_id_override_cannot_weaken_a_deny_or_the_guard`.
pub fn load(checkout: Option<&Path>) -> (RuleSet, Option<String>) {
    let embedded = match RuleSet::embedded() {
        Ok(s) => s,
        Err(e) => return (RuleSet::default(), Some(format!("hook-rules: {e}"))),
    };
    let Some(path) = checkout.map(|c| c.join(OVERRIDE_PATH)) else {
        return (embedded, None);
    };
    let origin = path.display().to_string();
    let parsed = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (embedded, None),
        Err(e) => Err(RuleError::Read {
            origin: origin.clone(),
            msg: e.to_string(),
        }),
        Ok(text) => RuleSet::parse(&text, &origin),
    };
    match parsed {
        Ok(set) => {
            let (merged, notes) = embedded.merged(set, &origin);
            (merged, (!notes.is_empty()).then(|| notes.join("\n")))
        }
        Err(e) => (
            embedded,
            Some(format!(
                "hook-rules: {e}; override skipped (fail open), embedded rules kept"
            )),
        ),
    }
}
