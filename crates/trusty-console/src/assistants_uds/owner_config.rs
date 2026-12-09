//! Where the owner-ask settings come from (#12453, #13070).
//!
//! Why: `trusty-console service install` rewrites the launchd plist with no
//! environment, so a setting held only in an environment variable is lost on
//! every reinstall. The owner login and the owner token file therefore live in
//! the console's `~/.trusty-tools/trusty-console/config.yaml`
//! (`docs/reference/config-convention.md`); the environment variables stay as
//! overrides.
//! What: [`OwnerConfig::load`] reads `assistants.owner_login` and
//! `assistants.owner_token_file` once at startup. Each environment variable,
//! when set and not blank, wins over its key. Both values must resolve, and the
//! token file path must be absolute after a leading `~/` is expanded;
//! otherwise there is no owner config and no ask is ever the owner's.
//! Test: `owner_token_tests::config_*`.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The crate name that names the console's config directory.
pub const CONFIG_CRATE: &str = "trusty-console";

/// Overrides `assistants.owner_login`, e.g. `owner@example.com`.
pub const OWNER_LOGIN_ENV: &str = "TRUSTY_CONSOLE_OWNER_LOGIN";

/// Overrides `assistants.owner_token_file`: the path of the shared owner secret.
pub const OWNER_TOKEN_FILE_ENV: &str = "TRUSTY_CONSOLE_OWNER_TOKEN_FILE";

/// The request header that carries the owner secret (#13070).
pub const OWNER_TOKEN_HEADER: &str = "x-ta-owner-token";

/// The `config.yaml` document; every other top-level key is ignored here.
#[derive(Debug, Default, Deserialize)]
pub struct ConsoleConfigFile {
    /// The `assistants:` section.
    #[serde(default)]
    pub assistants: AssistantsSection,
}

/// `assistants:` in the console's `config.yaml`.
#[derive(Debug, Default, Deserialize)]
pub struct AssistantsSection {
    /// The Tailscale login whose untagged node may ask as the owner.
    #[serde(default)]
    pub owner_login: Option<String>,
    /// The owner token file; a leading `~/` is the home directory.
    #[serde(default)]
    pub owner_token_file: Option<String>,
}

/// The resolved owner settings: both are present, or there is no owner.
#[derive(Clone, PartialEq, Eq)]
pub struct OwnerConfig {
    /// The configured owner login, trimmed and not blank.
    pub login: String,
    /// The absolute path of the owner token file.
    pub token_file: PathBuf,
}

impl std::fmt::Debug for OwnerConfig {
    // #13070: the login is the owner's identity; keep it out of logs and panics.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnerConfig")
            .field("login", &"<redacted>")
            .field("token_file", &self.token_file)
            .finish()
    }
}

/// `raw` trimmed, or `None` when it is absent or blank.
fn non_blank(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

/// `raw` with a leading `~/` replaced by `home`; `None` unless the result is absolute.
fn token_path(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    let path = match raw.strip_prefix("~/") {
        Some(rest) => home?.join(rest),
        None => PathBuf::from(raw),
    };
    path.is_absolute().then_some(path)
}

impl OwnerConfig {
    /// Resolve the owner settings from the environment values and the config section.
    ///
    /// Why: one pure function, so every precedence and refusal case is testable
    /// without touching the process environment or the real home directory.
    /// What: each env value, when not blank, wins over its config key; `None`
    /// when either value is missing or blank, or the token path is not absolute.
    /// Test: `owner_token_tests::config_env_overrides_the_file`,
    /// `owner_token_tests::config_without_both_values_is_no_owner`.
    pub fn resolve(
        env_login: Option<&str>,
        env_token_file: Option<&str>,
        section: &AssistantsSection,
        home: Option<&Path>,
    ) -> Option<Self> {
        let login = non_blank(env_login).or(non_blank(section.owner_login.as_deref()))?;
        let file = non_blank(env_token_file).or(non_blank(section.owner_token_file.as_deref()))?;
        Some(Self {
            login: login.to_owned(),
            token_file: token_path(file, home)?,
        })
    }

    /// Read the config file at `path` and resolve it against the env values.
    ///
    /// What: an absent file is an empty section; a file that cannot be read or
    /// parsed is logged (path and key only, never a value) and also treated as
    /// empty, so a broken file turns owner asks off rather than on.
    /// Test: `owner_token_tests::config_file_round_trip_and_broken_file`.
    pub fn load_at(
        path: &Path,
        home: Option<&Path>,
        env_login: Option<&str>,
        env_token_file: Option<&str>,
    ) -> Option<Self> {
        let file = match trusty_common::crate_config::load_at::<ConsoleConfigFile>(path) {
            Ok(file) => file.unwrap_or_default(),
            Err(e) => {
                tracing::warn!("assistants: console config unusable, owner asks off: {e}");
                ConsoleConfigFile::default()
            }
        };
        Self::resolve(env_login, env_token_file, &file.assistants, home)
    }

    /// [`Self::load_at`] on `~/.trusty-tools/trusty-console/config.yaml` and
    /// the process environment, once at startup.
    pub fn load() -> Option<Self> {
        let path = trusty_common::crate_config::crate_config_path(CONFIG_CRATE)?;
        Self::load_at(
            &path,
            dirs::home_dir().as_deref(),
            std::env::var(OWNER_LOGIN_ENV).ok().as_deref(),
            std::env::var(OWNER_TOKEN_FILE_ENV).ok().as_deref(),
        )
    }
}
