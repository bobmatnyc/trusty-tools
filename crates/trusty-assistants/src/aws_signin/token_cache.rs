//! The SDK's SSO token cache file, read and written by ta (Db3).
//!
//! Why: ta refreshes the token before the SDK would (so two assistants make
//! one refresh, not two racing ones), and writes the token a device-code
//! sign-in returns. The SDK then reads the same file. The file holds a
//! refresh token that stays valid for days, so it must be owner-only.
//! What: [`CachedToken`] is the file's JSON, the field names aws-config 1.8
//! reads (`accessToken`, `expiresAt`, `refreshToken`, `clientId`,
//! `clientSecret`, `registrationExpiresAt`, `region`, `startUrl`); times are
//! RFC 3339 UTC. [`read`] refuses a file with any group or other bit before
//! it reads a byte. [`write()`] writes a 0600 temp file in a 0700 directory,
//! syncs it, and renames it over the old one. `Debug` prints no secret.
//! Test: `super::tests::cache_tests`.

use std::fmt;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use super::SignInError;
use super::isolation::{owner_only, refuse_wide};
use super::oidc::{Registration, TokenGrant};

/// One cached SSO token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedToken {
    /// The access token.
    pub access_token: String,
    /// When the access token expires.
    #[serde(with = "rfc3339")]
    pub expires_at: DateTime<Utc>,
    /// The refresh token, when the sign-in granted one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// The registered client id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The registered client secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// When the client registration expires.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "rfc3339_opt")]
    pub registration_expires_at: Option<DateTime<Utc>>,
    /// The Identity Center region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// The access portal URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_url: Option<String>,
}

impl fmt::Debug for CachedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedToken")
            .field("access_token", &"** redacted **")
            .field("expires_at", &self.expires_at)
            .field("refreshable", &self.refresh_token.is_some())
            .field("registration_expires_at", &self.registration_expires_at)
            .finish_non_exhaustive()
    }
}

impl CachedToken {
    /// The client registration this token was granted under, when it is
    /// complete and not expired at `now`.
    pub fn registration(&self, now: DateTime<Utc>) -> Option<Registration> {
        let expires_at = self.registration_expires_at.filter(|t| *t > now)?;
        Some(Registration {
            client_id: self.client_id.clone()?,
            client_secret: self.client_secret.clone()?,
            expires_at,
        })
    }

    /// Whether a refresh can be tried at `now`: a refresh token and a live
    /// registration.
    pub fn refreshable(&self, now: DateTime<Utc>) -> bool {
        self.refresh_token.is_some() && self.registration(now).is_some()
    }

    /// The token a refresh `grant` at `now` gives; a grant with no new refresh
    /// token keeps the old one.
    pub fn refreshed(&self, grant: TokenGrant, now: DateTime<Utc>) -> Self {
        Self {
            access_token: grant.access_token,
            expires_at: now + chrono::Duration::seconds(grant.expires_in),
            refresh_token: grant.refresh_token.or_else(|| self.refresh_token.clone()),
            ..self.clone()
        }
    }
}

/// The token in `path`; `None` when there is no file.
///
/// What: the mode is checked on the open handle before it is read; a file
/// with any group or other bit is [`SignInError::InsecurePermissions`]. A
/// file that is not a token is [`SignInError::Cache`], whose reason carries
/// the JSON error class and position, never file content.
/// Test: `super::tests::cache_tests::a_group_readable_cache_file_is_refused`,
/// `super::tests::cache_tests::a_written_token_reads_back_and_is_0600`.
pub fn read(path: &Path) -> Result<Option<CachedToken>, SignInError> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(SignInError::io(path)(source)),
    };
    let meta = file.metadata().map_err(SignInError::io(path))?;
    refuse_wide(path, &meta, 0o177)?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(SignInError::io(path))?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| SignInError::Cache {
            path: path.to_path_buf(),
            reason: format!(
                "{:?} error at line {} column {}",
                e.classify(),
                e.line(),
                e.column()
            ),
        })
}

/// Write `token` to `path`, owner-only, replacing any old file in one rename.
/// Test: `super::tests::cache_tests::a_written_token_reads_back_and_is_0600`.
pub fn write(path: &Path, token: &CachedToken) -> Result<(), SignInError> {
    let dir = path.parent().ok_or_else(|| SignInError::Cache {
        path: path.to_path_buf(),
        reason: "the path has no directory".into(),
    })?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(SignInError::io(dir))?;
    owner_only(dir, 0o077)?;
    let body = serde_json::to_vec_pretty(token).map_err(|e| SignInError::Cache {
        path: path.to_path_buf(),
        reason: format!("the token did not serialise: {:?}", e.classify()),
    })?;
    let temp = dir.join(format!(".ta-token-{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&body)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if let Err(source) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(SignInError::io(path)(source));
    }
    Ok(())
}

/// RFC 3339 UTC with whole seconds and `Z`, the form the SDK writes.
mod rfc3339 {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize as _, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::stamp(t))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        let text = String::deserialize(d)?;
        DateTime::parse_from_rfc3339(&text)
            .map(|t| t.with_timezone(&Utc))
            .map_err(serde::de::Error::custom)
    }
}

/// [`rfc3339`] for an optional time.
mod rfc3339_opt {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize as _, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
        match t {
            Some(t) => s.serialize_str(&super::stamp(t)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
        let Some(text) = Option::<String>::deserialize(d)? else {
            return Ok(None);
        };
        DateTime::parse_from_rfc3339(&text)
            .map(|t| Some(t.with_timezone(&Utc)))
            .map_err(serde::de::Error::custom)
    }
}

/// `t` as the SDK writes it: `2020-01-01T00:00:00Z`.
pub fn stamp(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}
