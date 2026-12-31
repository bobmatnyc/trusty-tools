//! The scope kind a spawn asks for: `pm` (the default) or `worker` (#14699).
//!
//! Why: a worker session must never issue a grant, to another session or to
//! itself, so its kind has to be fixed by tm at spawn. The spawn request is
//! the only input that sets it; nothing the session's own processes write
//! later is read.
//! What: [`SpawnKind`] parses the spawn option's wire value. A missing option
//! is [`SpawnKind::Pm`]; an unknown value is a typed [`UnknownSpawnKind`], and
//! the spawn is refused before any side effect.
//! Test: `spawn_kind_parses_pm_and_worker_and_refuses_junk`.

use std::str::FromStr;

/// The kind a spawn asks tm to record for the new session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SpawnKind {
    /// A PM session: it may issue, revoke and list grants.
    #[default]
    Pm,
    /// A worker session: it may hold grants, never issue them.
    Worker,
}

/// A spawn kind value that names neither `pm` nor `worker`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown session kind {0:?}: use \"pm\" or \"worker\"")]
pub struct UnknownSpawnKind(pub String);

impl FromStr for SpawnKind {
    type Err = UnknownSpawnKind;

    /// `pm` or `worker`, exactly; anything else is [`UnknownSpawnKind`].
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "pm" => Ok(Self::Pm),
            "worker" => Ok(Self::Worker),
            other => Err(UnknownSpawnKind(other.to_owned())),
        }
    }
}

impl SpawnKind {
    /// The kind of an optional spawn option: absent is [`SpawnKind::Pm`].
    ///
    /// # Errors
    ///
    /// [`UnknownSpawnKind`] for a value that is neither `pm` nor `worker`.
    pub fn from_option(raw: Option<&str>) -> Result<Self, UnknownSpawnKind> {
        raw.map_or(Ok(Self::Pm), str::parse)
    }

    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pm => "pm",
            Self::Worker => "worker",
        }
    }
}
