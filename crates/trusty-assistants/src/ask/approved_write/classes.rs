//! The per-tool write class table: runtime config, read at every call
//! (#13321).
//!
//! Why: the owner decides per tool whether a write runs free, needs his
//! approval, or is refused, and changes that without a rebuild or a daemon
//! restart.
//! What: the `[write_classes]` table of the instance's `config.toml`, one row
//! per tool: `own_tasks = "free"`. Classes are [`WriteClass`]. A tool with
//! no row is [`WriteClass::Approve`], so an unset table, and a write tool the
//! table does not know, needs the owner's approval. Rows may name any tool,
//! so a row can be written before its tool ships. [`class_now`] reads the
//! file on every call; a file that cannot be read or parsed, a value that is
//! not a table, a non-string row or an unknown class refuses every write.
//! Test: `crate::ask::tests::approved_write_tests` — the class tests.

use std::collections::BTreeMap;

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

    /// The class rows in the text of a `config.toml`.
    ///
    /// What: no `write_classes` key is no row. The first bad row fails the
    /// whole table, so no partial table survives.
    /// Test: `crate::ask::tests::approved_write_tests::a_bad_class_table_refuses_every_write`.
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
        for (tool, class) in table {
            let raw = class
                .as_str()
                .ok_or_else(|| ClassError::WrongType(tool.clone()))?;
            let class = WriteClass::parse(raw).ok_or_else(|| ClassError::UnknownClass {
                tool: tool.clone(),
                class: raw.to_string(),
            })?;
            rows.insert(tool.clone(), class);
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
    match WriteClasses::read(home) {
        Ok(classes) => classes.class_of(tool),
        Err(e) => {
            tracing::warn!(
                instance = %home.id(),
                tool,
                error = %e,
                "ask: write classes refused; the write is refused"
            );
            WriteClass::Refused
        }
    }
}
