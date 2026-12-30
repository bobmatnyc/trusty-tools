//! The owner channel a sign-in notice goes through (Db3).
//!
//! Why: a lapse needs the owner, and a device code is phishing bait, so it
//! may reach the owner only, and never through a model: the notice must not
//! need inference to be made, shown or finished.
//! What: [`Notice`] is one message: sign-in needed, a device code to approve,
//! the flow's end, signed in, or expires soon. [`OwnerChannel`] delivers one.
//! [`LocalNotices`] is the production channel: one JSON line per notice in
//! `<home>/.trusty-agents/aws-signin/notices.jsonl` (0600, in a 0700
//! directory), which `ta aws-sign-in status` shows at the owner's terminal,
//! plus one log line naming the kind only. No push channel to the owner
//! exists in ta today; one can implement this trait.
//! Test: `super::tests::keeper_tests` (a recording channel),
//! `super::tests::cache_tests::local_notices_are_owner_only_lines`.

use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::SignInError;
use super::isolation::owner_only;

/// How a device-code flow ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowOutcome {
    /// The owner approved; the token is cached.
    SignedIn,
    /// The owner refused the device code.
    Refused,
    /// The device code expired unanswered.
    Expired,
    /// The flow failed for another reason; state did not advance.
    Failed,
}

/// One message to the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Notice {
    /// The sign-in lapsed and no flow was started.
    SignInNeeded { session: String, reason: String },
    /// Approve this code on this page to sign the assistants in.
    DeviceCode {
        session: String,
        verification_uri: String,
        user_code: String,
        expires_at: DateTime<Utc>,
    },
    /// A device-code flow ended without a sign-in.
    FlowEnded {
        session: String,
        outcome: FlowOutcome,
    },
    /// The assistants are signed in again.
    SignedIn { session: String },
    /// The sign-in is expected to end by `ends_by`.
    ExpiresSoon {
        session: String,
        ends_by: DateTime<Utc>,
    },
}

impl Notice {
    /// The kind, for a log line that carries no code or URL.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SignInNeeded { .. } => "sign_in_needed",
            Self::DeviceCode { .. } => "device_code",
            Self::FlowEnded { .. } => "flow_ended",
            Self::SignedIn { .. } => "signed_in",
            Self::ExpiresSoon { .. } => "expires_soon",
        }
    }

    /// The text the owner reads.
    /// Test: `super::tests::keeper_tests::a_refused_device_code_leaves_the_sign_in_needed`.
    pub fn text(&self) -> String {
        match self {
            Self::SignInNeeded { session, reason } => format!(
                "AWS sign-in `{session}` needs you: {reason}. Run `ta aws-sign-in start` to sign in."
            ),
            Self::DeviceCode {
                session,
                verification_uri,
                user_code,
                expires_at,
            } => format!(
                "AWS sign-in `{session}`: open {verification_uri} and approve code {user_code} \
                 before {}. Only you approve it; ignore it if you did not expect it.",
                super::token_cache::stamp(expires_at)
            ),
            Self::FlowEnded { session, outcome } => {
                format!("AWS sign-in `{session}` ended without a sign-in: {outcome:?}.")
            }
            Self::SignedIn { session } => format!("AWS sign-in `{session}`: signed in."),
            Self::ExpiresSoon { session, ends_by } => format!(
                "AWS sign-in `{session}` is expected to end by {}; sign in again when asked.",
                super::token_cache::stamp(ends_by)
            ),
        }
    }
}

/// Delivers one [`Notice`] to the owner.
#[async_trait]
pub trait OwnerChannel: Send + Sync {
    /// Deliver `notice`; an error means the owner did not get it.
    async fn send(&self, notice: &Notice) -> Result<(), SignInError>;
}

/// The local notice file the owner reads with `ta aws-sign-in status`.
pub struct LocalNotices {
    path: PathBuf,
}

/// One line of the notice file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeLine {
    /// When it was written.
    pub at: DateTime<Utc>,
    /// The notice.
    #[serde(flatten)]
    pub notice: Notice,
}

impl LocalNotices {
    /// The notice file in the sign-in state directory `dir`.
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            path: dir.join("notices.jsonl"),
        }
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every line, oldest first; a missing file is empty.
    pub fn read_all(&self) -> Result<Vec<NoticeLine>, SignInError> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(SignInError::io(&self.path)(source)),
        };
        owner_only(&self.path, 0o177)?;
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                serde_json::from_str(l).map_err(|e| SignInError::Cache {
                    path: self.path.clone(),
                    reason: format!("a notice line is not valid: {:?}", e.classify()),
                })
            })
            .collect()
    }

    fn append(&self, line: &NoticeLine) -> Result<(), SignInError> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(SignInError::io(dir))?;
        let mut text = serde_json::to_string(line)
            .map_err(|e| SignInError::Channel(format!("{:?}", e.classify())))?;
        text.push('\n');
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)
            .map_err(SignInError::io(&self.path))?;
        owner_only(&self.path, 0o177)?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(SignInError::io(&self.path))
    }
}

#[async_trait]
impl OwnerChannel for LocalNotices {
    async fn send(&self, notice: &Notice) -> Result<(), SignInError> {
        let line = NoticeLine {
            at: Utc::now(),
            notice: notice.clone(),
        };
        self.append(&line)?;
        tracing::warn!(
            kind = notice.kind(),
            "AWS sign-in: a notice for the owner; run `ta aws-sign-in status`"
        );
        Ok(())
    }
}
