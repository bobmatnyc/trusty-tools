//! AWS IAM Identity Center sign-in for the assistants' Bedrock calls (Db3).
//!
//! Why: the assistants reach Bedrock through an SSO sign-in with short-lived,
//! refreshed credentials, never a long-lived key. When the sign-in lapses,
//! every assistant must see one "sign-in needed" state, the owner must get one
//! approval prompt, and no assistant may retry Bedrock in a loop.
//! What:
//! - [`settings`]: the `[aws_signin]` section of the global `config.toml`,
//!   with the two owner settings (`session_hours`, `self_start`).
//! - [`aws_files`] and [`isolation`]: the isolated AWS config is the only
//!   source of the profile, the chain ends at an `sso-session`, no static key
//!   exists, and the SSO token cache sits under an isolated, 0700 HOME that is
//!   not the owner's.
//! - [`token_cache`]: the SDK's token cache file, read only when it is 0600.
//! - [`oidc`]: the SSO-OIDC user sign-in calls (register, device
//!   authorization, token), behind the [`oidc::SsoOidc`] seam.
//! - [`board`]: the one shared record of the sign-in, under a file lock, so
//!   every assistant process sees the same lapse, the same pending flow and
//!   the same notice.
//! - [`keeper`]: refresh before the SDK would, one refresh at a time; a lapse
//!   starts at most one device-code flow ([`flow`]) or sends one notice;
//!   [`flights`] keeps the daemon up while a flow runs.
//! - [`gate`]: the inference wrapper that refuses a Bedrock call with
//!   "sign-in needed" before any model call.
//! - [`cli`]: `ta aws-sign-in status|start`, the owner's local surface.
//!
//! ta never calls an IAM or SSO-admin API: [`oidc`] holds the only AWS calls,
//! and they are the same unauthenticated user sign-in calls `aws sso login`
//! makes. No token, secret or account id is logged.
//! Test: `tests` — the whole module.

pub mod aws_files;
pub mod board;
pub mod channel;
pub mod cli;
pub mod flights;
pub mod flow;
pub mod gate;
pub mod isolation;
pub mod keeper;
pub mod oidc;
pub mod settings;
pub mod token_cache;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use thiserror::Error;

pub use settings::{SelfStart, SignInSettings};

/// The first words of every "sign-in needed" refusal; the ask maps it to
/// `AskError::SignInNeeded`.
pub const SIGN_IN_NEEDED: &str = "AWS sign-in needed";

/// Why an AWS sign-in step did not complete.
///
/// Why: the Fail-Open Check. Every failure is a variant, and no caller can
/// read a failure as a fresh credential.
/// What: messages name files, profiles and setting keys, never a token,
/// secret, account id or SSO start URL.
/// Test: `tests::isolation_tests`, `tests::cache_tests`, `tests::keeper_tests`.
#[derive(Debug, Error)]
pub enum SignInError {
    /// The `[aws_signin]` section is not usable.
    #[error("`[aws_signin]` is invalid: {0}")]
    Settings(String),

    /// The process could reach AWS settings or a key outside the isolated set.
    #[error("AWS sign-in isolation refused: {0}")]
    Isolation(String),

    /// A token cache file or directory is wider than owner-only.
    #[error(
        "`{}` has mode {mode:o}; the AWS sign-in needs it owner-only (0600 files, 0700 dirs)",
        path.display()
    )]
    InsecurePermissions { path: PathBuf, mode: u32 },

    /// A token cache file is not a readable token record.
    #[error("AWS SSO token cache `{}` is unusable: {reason}", path.display())]
    Cache { path: PathBuf, reason: String },

    /// The sign-in has lapsed; a person must sign in again.
    #[error("AWS sign-in needed: {0}")]
    SignInNeeded(String),

    /// An SSO-OIDC call failed.
    #[error("SSO-OIDC: {0}")]
    Oidc(#[from] oidc::OidcError),

    /// The owner channel did not take a notice.
    #[error("the sign-in notice was not delivered: {0}")]
    Channel(String),

    /// A sign-in state file could not be read or written.
    #[error("AWS sign-in state `{}` could not be used: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl SignInError {
    /// An [`Self::Io`] for `path`.
    pub(crate) fn io(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> Self {
        let path = path.into();
        move |source| Self::Io { path, source }
    }
}

/// Refuse, at a daemon's or the Runner's start, a Bedrock engine whose AWS
/// settings are not isolated.
///
/// Why: Db3 — the assistants must never fall back to the owner's `~/.aws`, a
/// static key, or the owner's SSO token cache.
/// What: with no `[aws_signin]` section nothing is checked (an install that
/// does not use the sign-in is unchanged). Otherwise the declared
/// `aws_profile` must be the section's `profile`, and
/// [`isolation::check_inference_process`] must pass. Without key mode the
/// sign-in half must pass too, since inference is the sign-in. In key mode
/// a sign-in fault only logs: it must never stop inference. A lapsed
/// sign-in never refuses the start: the daemon must run to start the
/// device-code flow.
/// Test: `tests::isolation_tests::a_declared_profile_other_than_the_settings_is_refused`,
/// `tests::key_tests::inference_survives_a_broken_sign_in`.
pub fn check_at_start(declared_profile: Option<&str>) -> Result<(), SignInError> {
    let Some(settings) = settings::load_for_process()? else {
        return Ok(());
    };
    check_declared(&settings, declared_profile)?;
    let key_chain = isolation::check_inference_process(&settings)?;
    settings::warn_short_session(&settings);
    let sign_in = isolation::check_sign_in_process(&settings);
    match (key_chain, sign_in) {
        (None, Err(e)) => return Err(e),
        (None, Ok(sign_in)) => tracing::info!(
            "AWS sign-in: profile `{}` resolves through sso-session `{}`; token cache under the isolated home",
            settings.profile,
            sign_in.session.name
        ),
        (Some(chain), Ok(sign_in)) => tracing::info!(
            "AWS sign-in: inference signs with the key chain `{}`; profile `{}` signs in through sso-session `{}`",
            chain.join(" <- "),
            settings.sign_in_profile(),
            sign_in.session.name
        ),
        (Some(chain), Err(e)) => tracing::warn!(
            error = %e,
            "AWS sign-in: inference signs with the key chain `{}`; the SSO sign-in is not usable and does not stop it",
            chain.join(" <- ")
        ),
    }
    Ok(())
}

/// The declared `aws_profile` must be the `[aws_signin]` profile.
/// Test: `tests::isolation_tests::a_declared_profile_other_than_the_settings_is_refused`.
pub(crate) fn check_declared(
    settings: &SignInSettings,
    declared: Option<&str>,
) -> Result<(), SignInError> {
    match declared {
        Some(name) if name == settings.profile => Ok(()),
        Some(name) => Err(SignInError::Isolation(format!(
            "the assistant declares `aws_profile = \"{name}\"`, but `[aws_signin] profile` is `{}`",
            settings.profile
        ))),
        None => Err(SignInError::Isolation(format!(
            "the assistant declares no `aws_profile`; `[aws_signin]` needs `{}`",
            settings.profile
        ))),
    }
}

/// Pin `AWS_CONFIG_FILE` and `AWS_SHARED_CREDENTIALS_FILE` to the isolated
/// files before any thread starts.
///
/// Why: the SDK reads both variables when it loads profiles; set at process
/// start they reach every Bedrock client and every daemon this process spawns.
/// What: with an `[aws_signin]` section, each variable that is unset is set to
/// the section's path. A variable already set is left as it is; the start
/// check refuses it when it differs. A section that does not load is left to
/// that check too.
/// Test: `tests::isolation_tests::the_pinned_env_names_the_isolated_files`.
pub fn pin_process_env() {
    let Ok(Some(settings)) = settings::load_for_process() else {
        return;
    };
    for (name, value) in isolation::pinned_env(&settings) {
        if std::env::var_os(name).is_none() {
            // SAFETY: called from `cli::run_to_completion` before the tokio
            // runtime is built, while the process has one thread.
            unsafe { std::env::set_var(name, value) };
        }
    }
}
