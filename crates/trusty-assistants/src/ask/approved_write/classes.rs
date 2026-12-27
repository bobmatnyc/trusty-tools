//! The per-tool write class table: runtime config, read at every call
//! (#13321).
//!
//! Why: the owner decides per tool whether a write runs free, needs his
//! approval, or is refused, and changes that without a rebuild or a daemon
//! restart.
//! What: the `[write_classes]` table of the instance's `config.toml`, one row
//! per tool: `gmail_draft = "free"`. Classes are [`WriteClass`]. A tool with
//! no row is [`WriteClass::Approve`], so an unset table, and a write tool the
//! table does not know, needs the owner's approval. Rows may name any tool,
//! so a row can be written before its tool ships. [`class_now`] reads the
//! file on every call; a file that cannot be read or parsed, a value that is
//! not a table, a non-string row or an unknown class refuses every write.
//! #13317: a Google write is classed per call ([`class_now_for`]): by the
//! row of its call key ([`super::google::class_key`]), else the key's
//! default ([`super::google::DEFAULT_CLASSES`]); a key with neither is
//! refused. A whole-tool row for a tool with actions
//! ([`super::google::ACTION_TOOLS`]) refuses the whole table.
//! Test: `crate::ask::tests::approved_write_tests` — the class tests;
//! `crate::ask::tests::google_writes_tests` — the per-call classes.

use std::collections::BTreeMap;

use serde_json::Value;

use super::google;
use crate::assistants::AssistantHome;

/// The `config.toml` table holding the class rows.
pub const WRITE_CLASSES_TABLE: &str = "write_classes";

/// How one write tool runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteClass {
    /// Runs with no approval.
    Free,
    /// Recorded as a pending action; runs after `ta approve --yes`.
    Approve,
    /// Never runs.
    Refused,
}

impl WriteClass {
    /// The class a row's string names; `None` for any other string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "free" => Some(Self::Free),
            "approve" => Some(Self::Approve),
            "refused" => Some(Self::Refused),
            _ => None,
        }
    }

    /// The row string of this class.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Approve => "approve",
            Self::Refused => "refused",
        }
    }
}

/// Why a class table was refused; every variant refuses every write.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClassError {
    /// `config.toml` exists but could not be read.
    #[error("config.toml could not be read ({0})")]
    Unreadable(String),
    /// `config.toml` is not valid TOML; the parser's first line only.
    #[error("config.toml does not parse ({0})")]
    Malformed(String),
    /// `write_classes` is present but is not a table.
    #[error("`write_classes` is not a table")]
    NotATable,
    /// A row's value is not a string.
    #[error("`write_classes.{0}` is not a string")]
    WrongType(String),
    /// One `<tool>.<action>` row is written both quoted and dotted (#13317).
    #[error("`write_classes.{0}` is set twice")]
    Duplicate(String),
    /// A whole-tool row names a tool classed per action (#13317).
    #[error(
        "`write_classes.{tool}` sets a whole tool that is classed per action; write \
         per-action rows instead: {rows}"
    )]
    WholeToolRow {
        /// The tool the row names.
        tool: String,
        /// Its per-action rows, comma separated.
        rows: String,
    },
    /// A row's string is not `free`, `approve` or `refused`.
    #[error("`write_classes.{tool}` has the unknown class `{class}`")]
    UnknownClass {
        /// The tool the row names.
        tool: String,
        /// The class it asks for.
        class: String,
    },
}

/// One instance's class rows; a tool with no row is [`WriteClass::Approve`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteClasses {
    rows: BTreeMap<String, WriteClass>,
}

impl WriteClasses {
    /// The class of `tool`: its row, else [`WriteClass::Approve`].
    /// Test: `crate::ask::tests::approved_write_tests::an_unknown_write_tool_defaults_to_approve`.
    pub fn class_of(&self, tool: &str) -> WriteClass {
        self.rows.get(tool).copied().unwrap_or(WriteClass::Approve)
    }

    /// The class of one call of `tool` with `args`.
    ///
    /// Why: #13317 — the class of a Google write follows its arguments (an
    /// event with guests needs approval where one without runs free).
    /// What: a tool [`google::class_key`] does not key is [`Self::class_of`].
    /// Otherwise the key's own row, else the key's default; a key with
    /// neither is refused (an unknown action stays refused).
    /// Test: `crate::ask::tests::google_writes_tests::the_attendee_boundary_moves_a_calendar_call_to_approve`,
    /// `crate::ask::tests::google_writes_tests::an_unknown_action_of_a_google_tool_is_refused`,
    /// `crate::ask::tests::google_writes_tests::a_key_row_overrides_the_default`.
    pub fn class_of_call(&self, tool: &str, args: &Value) -> WriteClass {
        let Some(key) = google::class_key(tool, args) else {
            return self.class_of(tool);
        };
        self.rows
            .get(&key)
            .copied()
            .or_else(|| google::default_class(&key))
            .unwrap_or(WriteClass::Refused)
    }

    /// Require a literal opt-in for an approval-only tool.
    pub(crate) fn explicitly_approved(&self, tool: &str) -> bool {
        self.rows.get(tool) == Some(&WriteClass::Approve)
    }

    /// Whether a row names `tool` or one of its `<tool>.<action>` keys.
    /// Test: `crate::ask::tests::google_writes_tests::a_google_write_is_registered_only_where_a_row_names_it`.
    pub fn names_tool(&self, tool: &str) -> bool {
        let prefix = format!("{tool}.");
        self.rows
            .keys()
            .any(|row| row == tool || row.starts_with(&prefix))
    }

    /// The class rows in the text of a `config.toml`.
    ///
    /// What: no `write_classes` key is no row. The first bad row fails the
    /// whole table, so no partial table survives. #13317: a row whose value
    /// is a table of strings (the bare dotted key `own_tasks.delete = ...`
    /// parses so) is one `<tool>.<action>` row per entry; the quoted key
    /// `"own_tasks.delete" = ...` is the same row. A whole-tool row for a
    /// tool classed per action is [`ClassError::WholeToolRow`], naming the
    /// rows to write instead.
    /// Test: `crate::ask::tests::approved_write_tests::a_bad_class_table_refuses_every_write`,
    /// `crate::ask::tests::google_writes_tests::a_key_row_overrides_the_default`,
    /// `crate::ask::tests::google_writes_tests::a_whole_tool_row_for_a_tool_with_actions_refuses_the_table`.
    pub fn parse(raw: &str) -> Result<Self, ClassError> {
        let doc: toml::Table = toml::from_str(raw).map_err(|e| {
            // The first line names the position, never a value from the file.
            let reason = e.to_string();
            ClassError::Malformed(reason.lines().next().unwrap_or("invalid TOML").into())
        })?;
        let Some(value) = doc.get(WRITE_CLASSES_TABLE) else {
            return Ok(Self::default());
        };
        let table = value.as_table().ok_or(ClassError::NotATable)?;
        let mut rows = BTreeMap::new();
        let mut add = |key: String, value: &toml::Value| -> Result<(), ClassError> {
            let class = row_class(&key, value)?;
            // #13317: a quoted and a dotted spelling of one row: refuse both.
            match rows.insert(key.clone(), class) {
                Some(_) => Err(ClassError::Duplicate(key)),
                None => Ok(()),
            }
        };
        for (tool, class) in table {
            match class.as_table() {
                // #13317: `[write_classes.<tool>]` or dotted keys, one level.
                Some(actions) => {
                    for (action, class) in actions {
                        add(format!("{tool}.{action}"), class)?;
                    }
                }
                // #13317: fail closed; a whole row could loosen guest events.
                None if google::ACTION_TOOLS.contains(&tool.as_str()) => {
                    return Err(ClassError::WholeToolRow {
                        tool: tool.clone(),
                        rows: google::action_rows(tool),
                    });
                }
                None => add(tool.clone(), class)?,
            }
        }
        Ok(Self { rows })
    }

    /// The rows of `home`'s `config.toml`; an absent file is no row.
    /// Test: `crate::ask::tests::approved_write_tests::a_config_change_flips_a_write_between_free_and_approve`.
    pub fn read(home: &AssistantHome) -> Result<Self, ClassError> {
        match std::fs::read_to_string(home.config_path()) {
            Ok(raw) => Self::parse(&raw),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ClassError::Unreadable(e.to_string())),
        }
    }
}

/// The class a row's `value` names for row `key`.
fn row_class(key: &str, value: &toml::Value) -> Result<WriteClass, ClassError> {
    let raw = value
        .as_str()
        .ok_or_else(|| ClassError::WrongType(key.to_string()))?;
    WriteClass::parse(raw).ok_or_else(|| ClassError::UnknownClass {
        tool: key.to_string(),
        class: raw.to_string(),
    })
}

/// The class of `tool` for `home`, read from disk now.
///
/// Why: a change to `[write_classes]` applies to the next call, with no
/// rebuild and no restart.
/// What: [`WriteClasses::read`] then [`WriteClasses::class_of`]; any
/// [`ClassError`] is logged and is [`WriteClass::Refused`] (fail closed: an
/// owner's `refused` row in a file with a typo must not loosen).
/// Test: `crate::ask::tests::approved_write_tests::a_config_change_flips_a_write_between_free_and_approve`,
/// `crate::ask::tests::approved_write_tests::a_bad_class_table_refuses_every_write`.
pub fn class_now(home: &AssistantHome, tool: &str) -> WriteClass {
    read_or_refuse(home, tool).map_or(WriteClass::Refused, |classes| classes.class_of(tool))
}

/// The class of one call of `tool` with `args` for `home`, read from disk now.
///
/// What: [`WriteClasses::read`] then [`WriteClasses::class_of_call`]; any
/// [`ClassError`] is [`WriteClass::Refused`], as in [`class_now`].
/// Test: `crate::ask::tests::google_writes_tests::the_attendee_boundary_moves_a_calendar_call_to_approve`,
/// `crate::ask::tests::approved_write_tests::a_bad_class_table_refuses_every_write`.
pub fn class_now_for(home: &AssistantHome, tool: &str, args: &Value) -> WriteClass {
    read_or_refuse(home, tool).map_or(WriteClass::Refused, |classes| {
        classes.class_of_call(tool, args)
    })
}

/// `home`'s rows, or `None` (logged) when the table is refused.
fn read_or_refuse(home: &AssistantHome, tool: &str) -> Option<WriteClasses> {
    WriteClasses::read(home)
        .inspect_err(|e| {
            tracing::warn!(
                instance = %home.id(),
                tool,
                error = %e,
                "ask: write classes refused; the write is refused"
            );
        })
        .ok()
}
