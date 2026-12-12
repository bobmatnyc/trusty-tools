//! The repository and base commit a diff file or stdin names for its repo
//! skills (#13456, DOC-93 RS-53).
//!
//! Why: a diff piped to `run --local-diff` carries no base commit, so it read
//! no repo skill (RS-45). `run --skills-repo --skills-base-sha` names both,
//! and the skills are read through the hosted path's Contents API reader.
//! What: [`SkillsPin`] checks the two values once, holds the resolved token
//! out of every `Debug` rendering, and turns a value that must not reach a
//! request into the one named skip [`SkillsPin::target`] returns.
//! [`SKILLS_BUDGET`] bounds the whole read.
//! Test: `pin_tests.rs` in this directory.

use std::fmt;
use std::time::Duration;

use crate::config::repo_config::REPO_CONFIG_FILENAME;
use crate::models::{RepoSkillsRecord, SkipKind, SkippedSkill};

/// Longest a pinned review spends reading its config and skills (#13456).
///
/// Why: each Contents API read has a 10-second timeout, so one config read
/// and 32 skill reads could take 330 seconds.
pub const SKILLS_BUDGET: Duration = Duration::from_secs(30);

/// Longest caller-supplied value echoed into a skip reason.
const ECHO_CAP_CHARS: usize = 120;

/// `--skills-repo` and `--skills-base-sha`, checked, plus the token (#13456).
///
/// Why: DOC-93 RS-55 — a malformed value or a missing token is a named skip
/// with no request made, never a failed review; the token must never reach
/// `Debug` output.
/// What: [`Self::new`] checks the values; [`Self::needs_token`] says whether
/// the caller should resolve a token; [`Self::with_token`] stores it.
/// Test: `malformed_pin_is_a_named_skip_with_no_request`,
/// `missing_token_is_a_named_skip_with_no_request`, `token_never_reaches_any_output`.
#[derive(Clone, PartialEq, Eq)]
pub struct SkillsPin {
    repo: String,
    base_sha: String,
    state: PinState,
}

#[derive(Clone, PartialEq, Eq)]
enum PinState {
    /// Well-formed values; no token stored yet.
    NeedsToken,
    /// Well-formed values and a non-empty token.
    Ready(String),
    /// No request may be made, for this reason.
    Refused(String),
}

/// A pin that may be read: `owner/repo` at `sha` with `token`.
pub(super) struct PinTarget<'a> {
    pub(super) owner: &'a str,
    pub(super) repo: &'a str,
    pub(super) sha: &'a str,
    pub(super) token: &'a str,
}

impl SkillsPin {
    /// Check `repo` (`OWNER/REPO`) and `base_sha` (40 lowercase hex characters).
    ///
    /// What: the owner and repository names use the characters the Contents
    /// API reader accepts (`[A-Za-z0-9._-]`, no leading `.`); anything else
    /// is a refused pin naming the flag.
    pub fn new(repo: &str, base_sha: &str) -> Self {
        let echo = |s: &str| s.chars().take(ECHO_CAP_CHARS).collect::<String>();
        let state = if split_repo(repo).is_none() {
            let shown = echo(repo);
            PinState::Refused(format!("--skills-repo {shown:?} is not OWNER/REPO"))
        } else if !is_commit_sha(base_sha) {
            let shown = echo(base_sha);
            PinState::Refused(format!(
                "--skills-base-sha {shown:?} is not a 40-character lowercase hex commit SHA"
            ))
        } else {
            PinState::NeedsToken
        };
        Self {
            repo: repo.to_string(),
            base_sha: base_sha.to_string(),
            state,
        }
    }

    /// Whether the values are well-formed and no token is stored yet.
    pub fn needs_token(&self) -> bool {
        self.state == PinState::NeedsToken
    }

    /// Store the resolved token, or refuse with `Err`'s reason (#13456).
    ///
    /// What: an empty token is no token. A refused pin stays refused.
    pub fn with_token(mut self, token: Result<String, String>) -> Self {
        if self.state != PinState::NeedsToken {
            return self;
        }
        self.state = match token {
            Ok(token) if !token.trim().is_empty() => PinState::Ready(token),
            Ok(_) => PinState::Refused("no GitHub token: the resolved token is empty".into()),
            Err(why) => PinState::Refused(format!("no GitHub token: {why}")),
        };
        self
    }

    /// The target to read, or the record naming why nothing is read.
    ///
    /// What: a refused pin, or one whose token was never resolved, is one
    /// `no_base` skip named `.trusty-review.toml` whose reason ends "no
    /// request was made". `base_sha` is recorded only when it is well-formed.
    pub(super) fn target(&self) -> Result<PinTarget<'_>, RepoSkillsRecord> {
        let why = match &self.state {
            PinState::Ready(token) => {
                if let Some((owner, repo)) = split_repo(&self.repo) {
                    return Ok(PinTarget {
                        owner,
                        repo,
                        sha: &self.base_sha,
                        token,
                    });
                }
                "--skills-repo is not OWNER/REPO".to_string() // unreachable: checked in `new`
            }
            PinState::NeedsToken => "no GitHub token was resolved".to_string(),
            PinState::Refused(why) => why.clone(),
        };
        let base_sha = if is_commit_sha(&self.base_sha) {
            self.base_sha.clone()
        } else {
            String::new()
        };
        Err(RepoSkillsRecord {
            base_sha,
            skipped: vec![SkippedSkill {
                name: REPO_CONFIG_FILENAME.to_string(),
                kind: SkipKind::NoBase,
                reason: format!("{why}; no request was made"),
            }],
            ..RepoSkillsRecord::default()
        })
    }
}

// #13456: the token is never rendered, only whether one is held.
impl fmt::Debug for SkillsPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match &self.state {
            PinState::NeedsToken => "needs_token".to_string(),
            PinState::Ready(_) => "ready (token redacted)".to_string(),
            PinState::Refused(why) => format!("refused: {why}"),
        };
        f.debug_struct("SkillsPin")
            .field("repo", &self.repo)
            .field("base_sha", &self.base_sha)
            .field("state", &state)
            .finish()
    }
}

/// `OWNER/REPO` split into its two names, or `None` when malformed.
fn split_repo(repo: &str) -> Option<(&str, &str)> {
    let (owner, name) = repo.split_once('/')?;
    let ok = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && !s.starts_with('.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    (ok(owner) && ok(name)).then_some((owner, name))
}

/// Exactly 40 lowercase hex characters (#13456 criterion 7).
fn is_commit_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
