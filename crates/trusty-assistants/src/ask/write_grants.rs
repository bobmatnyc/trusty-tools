//! Per-instance opt-in for the own-write tools (#12921).
//!
//! Why: `own_tasks` and `own_calendar` write with no approval and no origin
//! check. Registered for every instance, they gave each one free Google
//! writes. Default is deny: an instance gets one only when its own
//! `config.toml` grants it.
//! What: [`WriteGrants::read`] parses the `[grants]` table of the home's
//! `config.toml`, one row per tool: `own_tasks = "free"`. The instance is the
//! home the file sits in. Only [`GRANTABLE_TOOLS`] are accepted: `own_tasks` and
//! `own_calendar` with the class [`FREE`], and (#12453) `send_email` with the
//! class [`APPROVE`] — absent the row, `send_email` is not registered, and with
//! it the owner-approval flow of `mail` is unchanged. A file that cannot be read or
//! parsed, a `grants` value that is not a table, an unknown tool, a non-string value or an unknown
//! class is a [`GrantError`]; [`WriteGrants::for_home`] then grants nothing
//! and logs the refusal.
//! Test: `super::tests::write_grants_tests` — the whole module.

use std::collections::BTreeSet;

use super::calendar::CALENDAR_TOOL_NAME;
use super::mail::SEND_EMAIL_TOOL_NAME;
use super::tasks::TASKS_TOOL_NAME;
use crate::assistants::AssistantHome;

/// The `config.toml` table holding the grant rows.
pub const GRANTS_TABLE: &str = "grants";

/// The class of a write that runs with no approval.
pub const FREE: &str = "free";

/// The class of a send that runs only after the owner approves the draft.
pub const APPROVE: &str = "approve";

/// The tools a `[grants]` row may name.
pub const GRANTABLE_TOOLS: &[&str] = &[TASKS_TOOL_NAME, CALENDAR_TOOL_NAME, SEND_EMAIL_TOOL_NAME];

/// The one class a grant row for `tool` may hold: `send_email` takes
/// [`APPROVE`] (#12453, its approval flow is unchanged), the own-write tools
/// [`FREE`].
fn class_of(tool: &str) -> &'static str {
    if tool == SEND_EMAIL_TOOL_NAME {
        APPROVE
    } else {
        FREE
    }
}

/// Why a home's grants were refused; every variant grants nothing.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GrantError {
    /// `config.toml` exists but could not be read.
    #[error("config.toml could not be read ({0})")]
    Unreadable(String),
    /// `config.toml` is not valid TOML; the parser's first line only.
    #[error("config.toml does not parse ({0})")]
    Malformed(String),
    /// `grants` is present but is not a table.
    #[error("`grants` is not a table")]
    NotATable,
    /// A row names a tool outside [`GRANTABLE_TOOLS`].
    #[error("`grants.{0}` names no grantable tool")]
    UnknownTool(String),
    /// A row's value is not a string.
    #[error("`grants.{0}` is not a string")]
    WrongType(String),
    /// A row's class is not the one its tool takes (`class_of`).
    #[error("`grants.{tool}` has the unsupported class `{class}`")]
    UnknownClass {
        /// The tool the row names.
        tool: String,
        /// The class it asks for.
        class: String,
    },
}

/// The own-write tools one instance is granted; the default grants none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteGrants {
    tools: BTreeSet<&'static str>,
}

impl WriteGrants {
    /// Whether `tool` is granted. Test: `a_grant_for_one_tool_registers_only_that_tool`.
    pub fn allows(&self, tool: &str) -> bool {
        self.tools.contains(tool)
    }

    /// The grants in the text of a `config.toml`.
    ///
    /// What: no `grants` key is no grant. Every row must name a
    /// [`GRANTABLE_TOOLS`] entry with its class string; the first row that
    /// does not fails the whole table, so no partial grant survives.
    /// Test: `a_bad_grant_registers_neither_tool_and_is_reported`.
    pub fn parse(raw: &str) -> Result<Self, GrantError> {
        let doc: toml::Table = toml::from_str(raw).map_err(|e| {
            // The first line names the position, never a value from the file.
            let reason = e.to_string();
            GrantError::Malformed(reason.lines().next().unwrap_or("invalid TOML").into())
        })?;
        let Some(value) = doc.get(GRANTS_TABLE) else {
            return Ok(Self::default());
        };
        let table = value.as_table().ok_or(GrantError::NotATable)?;
        let mut tools = BTreeSet::new();
        for (tool, class) in table {
            let known = GRANTABLE_TOOLS
                .iter()
                .find(|known| **known == tool.as_str())
                .ok_or_else(|| GrantError::UnknownTool(tool.clone()))?;
            match class.as_str() {
                Some(allowed) if allowed == class_of(known) => {
                    tools.insert(*known);
                }
                Some(other) => {
                    return Err(GrantError::UnknownClass {
                        tool: tool.clone(),
                        class: other.to_string(),
                    });
                }
                None => return Err(GrantError::WrongType(tool.clone())),
            }
        }
        Ok(Self { tools })
    }

    /// The grants of `home`'s `config.toml`; an absent file is no grant.
    /// Test: `a_bad_grant_registers_neither_tool_and_is_reported`.
    pub fn read(home: &AssistantHome) -> Result<Self, GrantError> {
        match std::fs::read_to_string(home.config_path()) {
            Ok(raw) => Self::parse(&raw),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(GrantError::Unreadable(e.to_string())),
        }
    }

    /// [`Self::read`], with any error logged and turned into no grant.
    /// Test: `an_instance_with_no_grant_gets_no_own_write_tool`.
    pub fn for_home(home: &AssistantHome) -> Self {
        Self::read(home).unwrap_or_else(|e| {
            // #12921: fail closed; a grant that cannot be read grants nothing.
            tracing::warn!(
                instance = %home.id(),
                error = %e,
                "ask: write grants refused; own_tasks and own_calendar are not registered"
            );
            Self::default()
        })
    }
}
