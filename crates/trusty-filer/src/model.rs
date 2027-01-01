//! What a caller hands in and reads: jobs, plans and the reasons in them.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::rules::Rule;

/// The format version of [`Plan`].
pub const PLAN_FORMAT: u32 = 1;

/// What the caller wants done.
///
/// What: one variant per primitive. Only `organize` exists; later primitives
/// add variants, so a `match` outside this crate needs a wildcard arm.
/// Test: `plan_and_job_survive_json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "job", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Job {
    /// Move files into folders by rule.
    Organize(Organize),
}

/// The `organize` job.
///
/// What: every source and the target are folders in the scope. Files are taken
/// from the sources, in order, and go into subfolders of the target.
/// Test: `one_plan_covers_several_sources_and_any_target_in_scope`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Organize {
    /// The folders whose files are looked at, with their subfolders.
    pub sources: Vec<PathBuf>,
    /// The folder under which the rules' folders lie.
    pub target: PathBuf,
    /// First match wins.
    pub rules: Vec<Rule>,
}

/// What `apply` would do, and what it leaves alone.
///
/// Why: the user reads this before anything changes.
/// What: ordered steps, the untouched entries with reasons, and warnings.
/// Test: `plan_writes_nothing`, `apply_refuses_an_unknown_plan_format`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Plan {
    /// [`PLAN_FORMAT`] when this version of the library made the plan.
    pub format: u32,
    /// The job's folders, resolved.
    pub folders: Vec<PathBuf>,
    /// The steps, in the order `apply` does them.
    pub ops: Vec<Op>,
    /// Entries that stay, each with its reason. A skipped folder stands for
    /// everything in it.
    pub skipped: Vec<Skip>,
    /// What the user should know before `apply`.
    pub warnings: Vec<Warning>,
}

impl Plan {
    /// Whether there is nothing to do.
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// One step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Op {
    /// Create one folder. Its parent exists by then.
    MakeDir {
        /// The new folder.
        path: PathBuf,
    },
    /// Move one file.
    Move {
        /// Where it is.
        from: PathBuf,
        /// Where it goes.
        to: PathBuf,
        /// Its content when the plan was made.
        stamp: Stamp,
        /// Why it goes there.
        why: Box<Confidence>,
    },
}

/// The content of a file at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    /// What was hashed.
    pub kind: StampKind,
    /// Size in bytes.
    pub len: u64,
    /// SHA-256 as 64 lowercase hex characters.
    pub sha256: String,
}

/// What a [`Stamp`] describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StampKind {
    /// The bytes of a regular file.
    File,
}

/// Why a decision was made, and how sure it is.
///
/// Why: #14734 criterion 3. A caller can show it or act on it, but it never
/// overrides a check in `apply`.
/// What: a method that yields no number leaves `score` and `margin` at `None`.
/// Test: `a_move_carries_the_confidence_record`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Confidence {
    /// The decision as a sentence.
    pub claim: String,
    /// How it was reached.
    pub method: Method,
    /// 0 to 1, or `None` when the method gives no score.
    pub score: Option<f32>,
    /// What speaks for it.
    pub reasons: Vec<String>,
    /// The next best decision, when there is one.
    pub runner_up: Option<String>,
    /// Distance to the runner-up in `score`.
    pub margin: Option<f32>,
    /// Evidence that was not looked at or not found.
    pub missing: Vec<String>,
    /// Evidence that speaks against it.
    pub conflicting: Vec<String>,
    /// What a careful user would check.
    pub checks: Vec<String>,
}

/// How a decision was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Method {
    /// The first matching rule. Deterministic, so it has no score.
    Rule,
}

/// An entry that stays where it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skip {
    /// The entry.
    pub path: PathBuf,
    /// Why.
    pub reason: SkipReason,
}

/// Why an entry stays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SkipReason {
    /// No rule matched.
    NoRule,
    /// It already lies in the folder of a rule that fits it.
    InPlace,
    /// A symbolic link.
    Symlink,
    /// A macOS package. Not entered.
    Package,
    /// The content is only in the cloud. Not read.
    Dataless,
    /// Hidden by name or by the Finder's flag.
    Hidden,
    /// A README stays with its folder.
    Readme,
    /// A folder with a `SKILL.md` stays whole.
    SkillFolder,
    /// A device, socket or pipe.
    NotAFile,
    /// The name is not UTF-8.
    NameNotUtf8,
    /// It could not be read, or it changed while it was read.
    Unreadable {
        /// The cause.
        detail: String,
    },
    /// The folder is on another volume than the target.
    OtherVolume,
    /// A move would cross the edge of a cloud-synced folder.
    CloudEdge,
    /// The destination name exists, or an equal name does.
    DestinationTaken {
        /// The entry that has the name.
        by: PathBuf,
    },
    /// The destination folder is one that Filer leaves alone.
    DestinationProtected {
        /// The folder.
        folder: PathBuf,
        /// Why it is left alone.
        detail: String,
    },
}

/// Something to read before `apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "warning", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Warning {
    /// The moves happen in a cloud-synced folder, so every device that syncs
    /// it shows them.
    CloudSynced {
        /// The synced folder.
        root: PathBuf,
    },
}

/// Whether `path` lies in one of `folders`.
pub(crate) fn within_any(path: &Path, folders: &[PathBuf]) -> bool {
    folders.iter().any(|f| path.starts_with(f))
}
