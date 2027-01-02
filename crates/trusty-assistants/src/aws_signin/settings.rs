//! `[aws_signin]`: where the isolated AWS files are, and the two owner
//! settings of the sign-in (Db3).
//!
//! Why: the owner decides how long one sign-in is expected to last and what
//! an assistant may start by itself when it lapses. AWS sets the real session
//! length (the Identity Center session duration, an admin setting outside
//! ta); ta never extends it.
//! What: [`SignInSettings`] is the section of `<home>/.trusty-agents/config.toml`.
//! `session_hours` (default [`DEFAULT_SESSION_HOURS`], 7 days) feeds only the
//! startup warning and the "expires soon" notice. `self_start` is `off`,
//! `notify` or `start-device-code` (the default). A config file with no
//! `aws_signin` text is "not configured"; a section that does not parse is an
//! error, never "not configured".
//!
//! Key mode (owner ruling: an inference-only key for the six models, OAuth
//! for everything else): with `key_profile`, Bedrock inference signs with
//! `profile`, a `role_arn` profile naming role `role_name` exactly, whose
//! `source_profile` is `key_profile`, the one profile allowed a static key,
//! and only in `credentials_file`. `sso_profile` is then the separate SSO
//! sign-in, and `models` the only Bedrock model ids inference may call.
//! Without `key_profile`, `profile` is the SSO profile itself and
//! `sso_profile` and `role_name` must be unset.
//! Test: `super::tests::settings_tests`, `super::tests::key_tests`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::SignInError;

/// The expected sign-in length when none is set: 7 days (owner ruling Dhx).
pub const DEFAULT_SESSION_HOURS: u32 = 168;

/// The longest session AWS allows (90 days), in hours.
pub const MAX_SESSION_HOURS: u32 = 90 * 24;

/// How long before the expected end the "expires soon" notice goes out, and
/// the session length under which the startup warning fires.
pub const EXPIRES_SOON_HOURS: u32 = 24;

/// What an assistant may start by itself when the sign-in lapses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SelfStart {
    /// Report the state only; no notice, no flow.
    Off,
    /// One notice per lapse; the owner starts the sign-in.
    Notify,
    /// One shared device-code flow per lapse; the owner approves it.
    #[default]
    StartDeviceCode,
}

/// The `[aws_signin]` section.
///
/// What: `config_file`, `credentials_file` and `profile` are required. The
/// credentials file has no default, so a key file that sits beside the config
/// (an older setup's) is never read unless it is named. Both paths must be
/// absolute, so no `~` resolves against a HOME the owner did not mean.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignInSettings {
    /// The isolated AWS config file.
    pub config_file: PathBuf,
    /// The isolated AWS credentials file; it must hold no static key.
    pub credentials_file: PathBuf,
    /// The profile every assistant declares as `[llm] aws_profile`.
    pub profile: String,
    /// The expected length of one sign-in, in hours. Documentation and the
    /// warning threshold only.
    #[serde(default = "default_session_hours")]
    pub session_hours: u32,
    /// What an assistant may start on its own when the sign-in lapses.
    #[serde(default)]
    pub self_start: SelfStart,
    /// Key mode: the source profile whose static key signs inference.
    #[serde(default)]
    pub key_profile: Option<String>,
    /// Key mode: the IAM role name `profile`'s `role_arn` must name exactly;
    /// required with `key_profile`.
    #[serde(default)]
    pub role_name: Option<String>,
    /// Key mode: the SSO profile of the sign-in; required with `key_profile`.
    #[serde(default)]
    pub sso_profile: Option<String>,
    /// The Bedrock model ids inference may call; required with `key_profile`.
    /// Empty: any Bedrock model.
    #[serde(default)]
    pub models: Vec<String>,
}

fn default_session_hours() -> u32 {
    DEFAULT_SESSION_HOURS
}

impl SignInSettings {
    /// The credentials file the SDK is pinned to.
    pub fn credentials_path(&self) -> PathBuf {
        self.credentials_file.clone()
    }

    /// The profile the SSO sign-in resolves from: `sso_profile` in key mode,
    /// else `profile`.
    pub fn sign_in_profile(&self) -> &str {
        self.sso_profile.as_deref().unwrap_or(&self.profile)
    }

    /// The section, checked.
    ///
    /// What: both paths absolute, `profile` not blank and not `default`,
    /// `session_hours` in 1..=[`MAX_SESSION_HOURS`].
    /// Test: `super::tests::settings_tests::an_out_of_range_setting_is_refused`.
    fn validated(self) -> Result<Self, SignInError> {
        let paths = [
            ("config_file", &self.config_file),
            ("credentials_file", &self.credentials_file),
        ];
        for (key, path) in paths {
            if !path.is_absolute() {
                return Err(SignInError::Settings(format!(
                    "`{key}` must be an absolute path"
                )));
            }
        }
        let profile = self.profile.trim();
        if profile.is_empty() || profile == "default" {
            return Err(SignInError::Settings(
                "`profile` must name a dedicated profile, not blank or `default`".into(),
            ));
        }
        self.validated_key_mode()?;
        if !(1..=MAX_SESSION_HOURS).contains(&self.session_hours) {
            return Err(SignInError::Settings(format!(
                "`session_hours` must be 1 to {MAX_SESSION_HOURS} (AWS allows up to 90 days)"
            )));
        }
        Ok(self)
    }
}

impl SignInSettings {
    /// Key mode needs a distinct `sso_profile` and a non-empty `models`.
    /// Test: `super::tests::key_tests::key_mode_needs_its_sso_profile_and_models`.
    fn validated_key_mode(&self) -> Result<(), SignInError> {
        let bad = |m: &str| Err(SignInError::Settings(m.to_owned()));
        let (key, sso) = (named(&self.key_profile), named(&self.sso_profile));
        if self.models.iter().any(|m| m.trim().is_empty()) {
            return bad("`models` holds a blank model id");
        }
        let Some(key) = key else {
            return match (&self.sso_profile, &self.role_name) {
                (None, None) => Ok(()),
                _ => bad(
                    "`sso_profile` and `role_name` are for key mode; set `key_profile` or remove them",
                ),
            };
        };
        match named(&self.role_name) {
            Some(role) if !role.contains(['/', ':']) => {}
            _ => return bad("`key_profile` needs `role_name`, the one IAM role inference assumes"),
        }
        let Some(sso) = sso else {
            return bad("`key_profile` needs `sso_profile`, the separate SSO sign-in");
        };
        let profile = self.profile.trim();
        if key == "default" || sso == "default" || key == profile || sso == profile || key == sso {
            return bad(
                "`profile`, `key_profile` and `sso_profile` must be three distinct, non-default profiles",
            );
        }
        if self.models.is_empty() {
            return bad("`key_profile` needs `models`, the Bedrock model ids inference may call");
        }
        Ok(())
    }
}

/// A set, non-blank profile name.
fn named(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// The section in the text of one `config.toml`; `None` when it has none.
/// Test: `super::tests::settings_tests::the_defaults_are_seven_days_and_start_device_code`.
pub fn parse(text: &str) -> Result<Option<SignInSettings>, SignInError> {
    // An existing install's config is not parsed again when it has no section.
    if !text.contains("aws_signin") {
        return Ok(None);
    }
    #[derive(Deserialize)]
    struct Wrapper {
        #[serde(default)]
        aws_signin: Option<SignInSettings>,
    }
    let wrapper: Wrapper = toml::from_str(text)
        .map_err(|e| SignInError::Settings(format!("config.toml does not parse: {e}")))?;
    wrapper
        .aws_signin
        .map(SignInSettings::validated)
        .transpose()
}

/// The section from `<home>/.trusty-agents/config.toml`.
///
/// What: a missing file is `None`; any other read failure is an error.
/// Test: `super::tests::settings_tests::a_missing_config_file_is_not_configured`.
pub fn load_from_home(home: &Path) -> Result<Option<SignInSettings>, SignInError> {
    let path = crate::assistants::app_dir(home).join("config.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SignInError::Io { path, source }),
    }
}

/// [`load_from_home`] for this process's `HOME`; `None` with no `HOME`.
pub fn load_for_process() -> Result<Option<SignInSettings>, SignInError> {
    match std::env::var_os("HOME") {
        Some(home) => load_from_home(Path::new(&home)),
        None => Ok(None),
    }
}

/// Log, once at start, when the expected session is shorter than a day.
///
/// Why: under a short session unattended assistants stop until a person signs
/// in again; the owner chose a multi-day session (ruling Dhx).
pub(crate) fn warn_short_session(settings: &SignInSettings) {
    if settings.session_hours < EXPIRES_SOON_HOURS {
        tracing::warn!(
            session_hours = settings.session_hours,
            "AWS sign-in: the expected session is under a day; assistants will need a new sign-in at least daily"
        );
    }
}
