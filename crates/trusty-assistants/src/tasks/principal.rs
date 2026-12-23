//! Who owns, targets, creates or changes a list or task (#13437).
//!
//! Why: list owner, target, creator, acting assistant and the per-edit `by`
//! are separate facts, and each names either a person or an assistant; one
//! type keeps the two kinds apart.
//! What: [`Principal`] is `user:<id>` or `assistant:<id>`, stored as that
//! string. An id is 1 to 64 of `A-Z a-z 0-9 . _ @ -`. The CLI owner is
//! [`Principal::owner`], `user:owner`.
//! Test: `super::tests::access_tests::a_principal_parses_only_its_two_forms`.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::TaskError;
use crate::assistants::AssistantHome;

/// The id of the CLI owner, the person at the machine (`user:owner`).
pub const OWNER_ID: &str = "owner";

/// Longest principal id.
const MAX_ID_LEN: usize = 64;

/// A person or an assistant.
/// Test: `super::tests::access_tests::a_principal_parses_only_its_two_forms`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Principal {
    /// `user:<id>`.
    User(String),
    /// `assistant:<instance id>`.
    Assistant(String),
}

impl Principal {
    /// The CLI owner, `user:owner`.
    pub fn owner() -> Self {
        Self::User(OWNER_ID.to_string())
    }

    /// The assistant whose home this is. An instance id always parses back:
    /// its characters are a subset of a principal id's.
    pub fn of_home(home: &AssistantHome) -> Self {
        Self::Assistant(home.id().as_str().to_string())
    }

    /// Parse `user:<id>` or `assistant:<id>`.
    ///
    /// What: refuses any other prefix, an empty or over-long id, and an id
    /// holding a character outside `A-Z a-z 0-9 . _ @ -`.
    /// Test: `super::tests::access_tests::a_principal_parses_only_its_two_forms`.
    pub fn parse(raw: &str) -> Result<Self, TaskError> {
        let bad = || {
            TaskError::Invalid(format!(
                "`{raw}` is not a principal; give user:<id> or assistant:<id>"
            ))
        };
        let (kind, id) = raw.split_once(':').ok_or_else(bad)?;
        let valid = (1..=MAX_ID_LEN).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'@' | b'-'));
        if !valid {
            return Err(bad());
        }
        match kind {
            "user" => Ok(Self::User(id.to_string())),
            "assistant" => Ok(Self::Assistant(id.to_string())),
            _ => Err(bad()),
        }
    }

    /// Whether this is an assistant.
    pub fn is_assistant(&self) -> bool {
        matches!(self, Self::Assistant(_))
    }

    /// The bare id, without its kind.
    pub fn id(&self) -> &str {
        match self {
            Self::User(id) | Self::Assistant(id) => id,
        }
    }
}

impl fmt::Display for Principal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::User(id) => write!(f, "user:{id}"),
            Self::Assistant(id) => write!(f, "assistant:{id}"),
        }
    }
}

impl TryFrom<String> for Principal {
    type Error = String;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw).map_err(|e| e.to_string())
    }
}

impl From<Principal> for String {
    fn from(principal: Principal) -> Self {
        principal.to_string()
    }
}
