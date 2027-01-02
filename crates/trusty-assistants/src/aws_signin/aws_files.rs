//! The isolated AWS config and credentials files, and the profile chain the
//! assistants sign with (Db3).
//!
//! Why: the SDK's own resolver falls back silently (a static key, a
//! `credential_process`, a `[default]` profile). ta must refuse each of those
//! before the SDK sees the files, and must know the `sso-session` the chain
//! ends at, to find its token cache file.
//! What: [`parse`] reads the AWS INI format into sections. [`resolve`] walks
//! `profile` through `role_arn` + `source_profile` steps to a profile with
//! `sso_session`, and returns that [`SsoSession`]. Refused: a missing
//! profile or session, a `[default]` section, a static key anywhere, a
//! `credential_process` / `credential_source` / `web_identity_token_file`, a
//! legacy `sso_start_url` profile, a cycle or a chain deeper than
//! [`MAX_CHAIN`]. Messages name profiles and keys, never a value.
//! Key mode: [`resolve_key_chain`] checks the one inference chain (a
//! `role_arn` profile over the key profile) and [`resolve_allowing`] lets
//! that key profile, and no other, hold the key pair in the credentials
//! file. [`parse_redacted`] reads a credentials file keeping only whether
//! each value is set, so no key value is held.
//! Test: `super::tests::isolation_tests`, `super::tests::key_tests`.

use std::collections::BTreeMap;

use super::SignInError;

/// The deepest `source_profile` chain accepted.
pub const MAX_CHAIN: usize = 4;

/// Keys that hold or produce a long-lived or outside credential.
const REFUSED_KEYS: [&str; 6] = [
    "aws_access_key_id",
    "aws_secret_access_key",
    "aws_session_token",
    "credential_process",
    "credential_source",
    "web_identity_token_file",
];

/// The static key pair the key profile alone may hold.
const KEY_PAIR: [&str; 2] = ["aws_access_key_id", "aws_secret_access_key"];

/// The only keys a credentials file may hold besides [`KEY_PAIR`]: the SDK
/// merges a credentials-file section over the config profile of that name,
/// so a `role_arn`, `source_profile`, `credential_process` or `sso_*` there
/// would change the chain the config file shows.
const CREDENTIALS_ALLOWED: [&str; 1] = ["region"];

/// What [`parse_redacted`] keeps of a non-empty value.
const SET: &str = "set";

/// One parsed AWS INI file: section header to its keys (lowercased).
pub type Sections = BTreeMap<String, BTreeMap<String, String>>;

/// The `[sso-session NAME]` a chain ends at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsoSession {
    /// The session name; the token cache file is named by its SHA-1.
    pub name: String,
    /// The access portal URL. Never logged.
    pub start_url: String,
    /// The Identity Center region the SSO-OIDC calls go to.
    pub region: String,
    /// `sso_registration_scopes`, split on commas.
    pub scopes: Vec<String>,
}

/// A resolved chain: the profiles walked, and the session it ends at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// Profile names from the declared one to the SSO one.
    pub chain: Vec<String>,
    /// The session the last profile names.
    pub session: SsoSession,
}

/// Parse one AWS INI file.
///
/// What: `[header]` lines open a section (whitespace inside collapsed);
/// `key = value` lines add a key, lowercased; `#` and `;` lines and blank
/// lines are skipped; an indented line continues a nested value and is
/// skipped. A repeated header merges into the first.
/// Test: `super::tests::isolation_tests::the_parser_reads_sections_and_skips_comments`.
pub fn parse(text: &str) -> Sections {
    parse_with(text, false)
}

/// [`parse`], keeping only whether each value is set ([`SET`] or empty).
/// Test: `super::tests::key_tests::a_redacted_parse_holds_no_key_value`.
pub fn parse_redacted(text: &str) -> Sections {
    parse_with(text, true)
}

fn parse_with(text: &str, redact: bool) -> Sections {
    let mut sections = Sections::new();
    let mut current: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let header = inner.split_whitespace().collect::<Vec<_>>().join(" ");
            sections.entry(header.clone()).or_default();
            current = Some(header);
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            continue;
        }
        let (Some(section), Some((key, value))) = (&current, trimmed.split_once('=')) else {
            continue;
        };
        sections
            .entry(section.clone())
            .or_default()
            .insert(key.trim().to_ascii_lowercase(), kept(value.trim(), redact));
    }
    sections
}

/// Resolve `profile` in the isolated `config` and `credentials` sections.
///
/// Test: `super::tests::isolation_tests::an_sso_session_profile_resolves`,
/// `super::tests::isolation_tests::a_role_chain_over_an_sso_profile_resolves`,
/// `super::tests::isolation_tests::every_outside_credential_is_refused`.
pub fn resolve(
    config: &Sections,
    credentials: &Sections,
    profile: &str,
) -> Result<Resolved, SignInError> {
    resolve_allowing(config, credentials, profile, None)
}

/// [`resolve`], with `key_profile` (key mode) allowed the key pair in the
/// credentials file.
pub fn resolve_allowing(
    config: &Sections,
    credentials: &Sections,
    profile: &str,
    key_profile: Option<&str>,
) -> Result<Resolved, SignInError> {
    refuse_defaults(config, credentials)?;
    refuse_static_keys(config, credentials, key_profile)?;
    refuse_credential_overrides(credentials, key_profile)?;
    let mut chain: Vec<String> = Vec::new();
    let mut name = profile.to_owned();
    loop {
        if chain.contains(&name) {
            return Err(refused(format!(
                "profile `{name}` is in a `source_profile` cycle"
            )));
        }
        if chain.len() >= MAX_CHAIN {
            return Err(refused(format!(
                "the chain from `{profile}` is deeper than {MAX_CHAIN} profiles"
            )));
        }
        let section = config.get(&format!("profile {name}")).ok_or_else(|| {
            refused(format!(
                "profile `{name}` is not defined in the isolated AWS config file"
            ))
        })?;
        chain.push(name.clone());
        if section.contains_key("sso_start_url") {
            return Err(refused(format!(
                "profile `{name}` uses the legacy `sso_start_url` form; use an `sso_session`"
            )));
        }
        if section.contains_key("role_arn") {
            name = section.get("source_profile").cloned().ok_or_else(|| {
                refused(format!(
                    "profile `{name}` has `role_arn` but no `source_profile`"
                ))
            })?;
            continue;
        }
        let session = section.get("sso_session").ok_or_else(|| {
            refused(format!(
                "profile `{name}` names no `sso_session`, so no sign-in backs it"
            ))
        })?;
        for key in ["sso_account_id", "sso_role_name"] {
            if !section.contains_key(key) {
                return Err(refused(format!("profile `{name}` has no `{key}`")));
            }
        }
        let session = sso_session(config, session)?;
        return Ok(Resolved { chain, session });
    }
}

/// The `[sso-session NAME]` section of `config`.
fn sso_session(config: &Sections, name: &str) -> Result<SsoSession, SignInError> {
    let section = config.get(&format!("sso-session {name}")).ok_or_else(|| {
        refused(format!(
            "sso-session `{name}` is not defined in the isolated AWS config file"
        ))
    })?;
    let get = |key: &str| {
        section
            .get(key)
            .filter(|v| !v.is_empty())
            .cloned()
            .ok_or_else(|| refused(format!("sso-session `{name}` has no `{key}`")))
    };
    let region = get("sso_region")?;
    if !region
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(refused(format!(
            "sso-session `{name}` has an unusable `sso_region`"
        )));
    }
    let scopes = section
        .get("sso_registration_scopes")
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_else(|| vec!["sso:account:access".to_owned()]);
    Ok(SsoSession {
        name: name.to_owned(),
        start_url: get("sso_start_url")?,
        region,
        scopes,
    })
}

/// A `[default]` section lets the SDK resolve something nobody declared.
fn refuse_defaults(config: &Sections, credentials: &Sections) -> Result<(), SignInError> {
    if config.contains_key("default") || config.contains_key("profile default") {
        return Err(refused(
            "the isolated AWS config file has a `[default]` profile".into(),
        ));
    }
    if credentials.contains_key("default") {
        return Err(refused(
            "the isolated AWS credentials file has a `[default]` profile".into(),
        ));
    }
    Ok(())
}

/// No profile in either file may hold or produce an outside credential; in
/// key mode `allowed` may hold the key pair, in the credentials file only.
fn refuse_static_keys(
    config: &Sections,
    credentials: &Sections,
    allowed: Option<&str>,
) -> Result<(), SignInError> {
    let files = [("config", config), ("credentials", credentials)];
    for (file, sections) in files {
        for (header, keys) in sections {
            let pair_ok = file == "credentials" && allowed == Some(header.as_str());
            let found = REFUSED_KEYS
                .iter()
                .find(|k| keys.contains_key(**k) && !(pair_ok && KEY_PAIR.contains(*k)));
            if let Some(key) = found {
                return Err(refused(format!(
                    "`[{header}]` in the isolated AWS {file} file sets `{key}`; \
                     the assistants sign in, they hold no key"
                )));
            }
        }
    }
    Ok(())
}

/// The key-mode inference chain: `[profile <profile>]` assumes the role
/// named `role_name` exactly from `source_profile = <key_profile>`, and the
/// credentials file holds `[<key_profile>]` only, with the key pair.
/// Returns `[profile, key_profile]`.
/// Test: `super::tests::key_tests::the_inference_chain_resolves_from_the_one_key_profile`,
/// `super::tests::key_tests::a_static_key_anywhere_else_is_refused`,
/// `super::tests::key_tests::a_credentials_file_cannot_change_the_chain`.
pub fn resolve_key_chain(
    config: &Sections,
    credentials: &Sections,
    profile: &str,
    key_profile: &str,
    role_name: &str,
) -> Result<Vec<String>, SignInError> {
    refuse_defaults(config, credentials)?;
    refuse_static_keys(config, credentials, Some(key_profile))?;
    refuse_credential_overrides(credentials, Some(key_profile))?;
    if let Some(other) = credentials.keys().find(|h| h.as_str() != key_profile) {
        return Err(refused(format!(
            "the isolated AWS credentials file has `[{other}]`; in key mode it holds `[{key_profile}]` only"
        )));
    }
    let section = config.get(&format!("profile {profile}")).ok_or_else(|| {
        refused(format!(
            "profile `{profile}` is not defined in the isolated AWS config file"
        ))
    })?;
    if !section.contains_key("role_arn")
        || section.get("source_profile").map(String::as_str) != Some(key_profile)
    {
        return Err(refused(format!(
            "profile `{profile}` must assume a role (`role_arn`) from \
             `source_profile = {key_profile}`, the inference key"
        )));
    }
    // The role is named exactly: a config edit cannot swap in another role.
    let named = section
        .get("role_arn")
        .filter(|arn| arn.starts_with("arn:aws"))
        .and_then(|arn| arn.rsplit_once(":role/"))
        .map(|(_, name)| name);
    if named != Some(role_name) {
        return Err(refused(format!(
            "profile `{profile}` must assume role `{role_name}` exactly; its `role_arn` names another role"
        )));
    }
    if let Some(key) = section.keys().find(|k| k.starts_with("sso_")) {
        return Err(refused(format!(
            "profile `{profile}` sets `{key}`; inference signs with the key chain only"
        )));
    }
    if let Some(base) = config.get(&format!("profile {key_profile}"))
        && let Some(key) = base
            .keys()
            .find(|k| *k == "role_arn" || *k == "source_profile" || k.starts_with("sso_"))
    {
        return Err(refused(format!(
            "profile `{key_profile}` sets `{key}`; the key profile holds a region only"
        )));
    }
    let keys = credentials.get(key_profile).ok_or_else(|| {
        refused(format!(
            "the isolated AWS credentials file has no `[{key_profile}]`; \
             the inference key is not provisioned"
        ))
    })?;
    for key in KEY_PAIR {
        if keys.get(key).is_none_or(|v| v.is_empty()) {
            return Err(refused(format!(
                "`[{key_profile}]` has no `{key}`; the inference key is not provisioned"
            )));
        }
    }
    if let Some(key) = keys
        .keys()
        .find(|k| !KEY_PAIR.contains(&k.as_str()) && k.as_str() != "region")
    {
        return Err(refused(format!(
            "`[{key_profile}]` in the credentials file sets `{key}`; only the key pair is allowed"
        )));
    }
    Ok(vec![profile.to_owned(), key_profile.to_owned()])
}

/// A credentials file holds key pairs and a region only; anything else would
/// change the chain the config file shows.
fn refuse_credential_overrides(
    credentials: &Sections,
    key_profile: Option<&str>,
) -> Result<(), SignInError> {
    for (header, keys) in credentials {
        let pair_ok = key_profile == Some(header.as_str());
        let found = keys.keys().find(|k| {
            let k = k.as_str();
            !CREDENTIALS_ALLOWED.contains(&k) && !(pair_ok && KEY_PAIR.contains(&k))
        });
        if let Some(key) = found {
            return Err(refused(format!(
                "`[{header}]` in the isolated AWS credentials file sets `{key}`; \
                 the credentials file may hold only the key pair of the key profile and a region"
            )));
        }
    }
    Ok(())
}

fn kept(value: &str, redact: bool) -> String {
    match (redact, value.is_empty()) {
        (false, _) => value.to_owned(),
        (true, true) => String::new(),
        (true, false) => SET.to_owned(),
    }
}

fn refused(reason: String) -> SignInError {
    SignInError::Isolation(reason)
}
