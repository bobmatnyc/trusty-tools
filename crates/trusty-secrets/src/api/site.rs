//! [`SiteOrigin`]: the exact site a header value may go to (#14196).
//!
//! Why: the account's `secrets.header_sites` list, an exec grant and a
//! resolve all name one site, and a check that compares them is only as good
//! as the spelling is unique. This type has one spelling per site.
//! What: a validated origin text. A spelling a browser would rewrite (upper
//! case, a default port, a trailing dot or slash) is refused, never
//! normalised, so equal text is the whole comparison.
//! Test: `api_site_origin_table`.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::SecretsError;

/// The longest origin accepted.
const MAX_ORIGIN_LEN: usize = 270;

/// One exact web origin, e.g. `https://preview.example.com`.
///
/// What: `https://host[:port]`, or `http://` for `127.0.0.1` and `localhost`
/// only. The host is lowercase ASCII labels of `[a-z0-9-]`; the port is
/// written only when it is not the scheme's default. No path, no user info,
/// no wildcard.
/// Test: `api_site_origin_table`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SiteOrigin(String);

impl SiteOrigin {
    /// Validate `raw` as an exact origin.
    ///
    /// # Errors
    ///
    /// [`SecretsError::InvalidName`]; its text never echoes `raw`.
    ///
    /// Test: `api_site_origin_table`.
    pub fn new(raw: &str) -> Result<Self, SecretsError> {
        let fail = |reason| {
            Err(SecretsError::InvalidName {
                what: "site origin",
                reason,
            })
        };
        if raw.len() > MAX_ORIGIN_LEN {
            return fail("is longer than 270 characters");
        }
        let (default_port, rest) = match (raw.strip_prefix("https://"), raw.strip_prefix("http://"))
        {
            (Some(rest), _) => ("443", rest),
            (_, Some(rest)) => ("80", rest),
            _ => return fail("must start with https:// (or http:// for localhost)"),
        };
        let (host, port) = match rest.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (rest, None),
        };
        if !host.split('.').all(is_label) {
            return fail("must be one exact lowercase host, with no path or wildcard");
        }
        if !port.is_none_or(|port| is_port(port, default_port)) {
            return fail("has a port that is not a plain, non-default port number");
        }
        if default_port == "80" && !matches!(host, "127.0.0.1" | "localhost") {
            return fail("may use http:// only for 127.0.0.1 or localhost");
        }
        Ok(Self(raw.to_owned()))
    }

    /// The origin text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether `label` is one lowercase host label.
fn is_label(label: &str) -> bool {
    !label.is_empty()
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether `port` is the one spelling of a port other than `default`.
fn is_port(port: &str, default: &str) -> bool {
    port != default
        && !port.starts_with('0')
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

impl fmt::Display for SiteOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for SiteOrigin {
    type Error = SecretsError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::new(&raw)
    }
}

impl From<SiteOrigin> for String {
    fn from(origin: SiteOrigin) -> String {
        origin.0
    }
}
