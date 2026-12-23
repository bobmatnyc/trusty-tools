//! The write guard: `dashboard_secrets.refusal` and the per-launch CSRF token.
//!
//! Why: a dashboard write (add, remind, the project lifecycle) changes the
//! Intent Ledger, the store or a checkout. A page on another site can make the
//! browser send a POST, so each write must prove it came from this page: the
//! Origin, Host and Content-Type checks, then the token only this page read
//! from `POST /api/projects/session` (#12717 PR3b).
//! What: [`Csrf`] holds the token, 32 random bytes from `/dev/urandom` in
//! URL-safe base64 (`secrets.token_urlsafe(32)`), made once per [`super::LiveViews`].
//! [`Csrf::refusal`] runs the Python checks in the Python order: method,
//! verb, Origin present, Host and Origin allowed, Host/Origin agreement,
//! Content-Type, token (every verb but `session`), Content-Length. The token
//! is compared in constant time ([`ct_eq`]).
//! Departures, both fail closed: a token that could not be made refuses
//! every write, `session` included (the Python cannot reach this state), and
//! an empty token never matches an empty header (`hmac.compare_digest` admits
//! `"" == ""`, unreachable in the Python because its token is never empty).
//! Test: `refusal_matches_the_python_order` and the other tests in
//! `csrf_tests.rs`.
// #12717: PR3b, the CSRF guard.

use std::io::{self, Read};

use crate::dashboard::serve::guard::{LOCAL_NAMES, host_allowed, origin_allowed};

/// `CSRF_HEADER`.
pub const CSRF_HEADER: &str = "X-Dash-Secrets-CSRF";
/// `MAX_BODY`: the largest guarded write body.
pub const MAX_BODY: usize = 64 * 1024;
/// `dashboard_secrets.VERBS`: the verbs the guard knows; any other is 404.
const VERBS: [&str; 11] = [
    "session",
    "list",
    "propose",
    "pending",
    "set",
    "remove",
    "copy",
    "doctor",
    "paste_preview",
    "paste_commit",
    "paste_cancel",
];

/// A refusal: status, code, message.
pub type Refusal = (u16, String, String);

fn refuse(status: u16, code: &str, message: &str) -> Option<Refusal> {
    Some((status, code.to_owned(), message.to_owned()))
}

/// Why: the per-launch token the page reads once and sends on every write.
/// What: `Some(token)`, or `None` when the random source failed; a `None`
/// refuses every write ([`Csrf::refusal`]).
/// Test: `two_instances_have_different_tokens`, `a_failed_token_refuses_every_write`.
pub struct Csrf {
    token: Option<String>,
}

impl Csrf {
    /// A token from `/dev/urandom`.
    pub fn generate() -> Self {
        Self::from_fill(|raw| std::fs::File::open("/dev/urandom")?.read_exact(raw))
    }

    /// A token from the 32 bytes `fill` writes; a failed fill leaves no token.
    pub fn from_fill(fill: impl FnOnce(&mut [u8]) -> io::Result<()>) -> Self {
        let mut raw = [0u8; 32];
        match fill(&mut raw) {
            Ok(()) => Self {
                token: Some(crate::chat::store::b64_urlsafe(&raw)),
            },
            Err(e) => {
                tracing::error!("dashboard CSRF token not made ({e}); every write is refused");
                Self { token: None }
            }
        }
    }

    /// The token, when one was made.
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    /// Why: `dashboard_secrets.refusal(method, verb, headers, port, names, ...)`.
    /// What: `None` admits the request; else the first failed check's
    /// status, code and message, in the order the module doc lists. `port`
    /// and `names` are the console's own origin port and tailnet names.
    /// Test: `refusal_matches_the_python_order`,
    /// `the_token_is_checked_for_every_verb_but_session`,
    /// `content_length_must_be_digits_within_the_cap`.
    pub fn refusal(
        &self,
        method: &str,
        verb: &str,
        header: &dyn Fn(&str) -> Option<String>,
        port: u16,
        names: &[String],
    ) -> Option<Refusal> {
        if method != "POST" {
            return refuse(405, "method_not_allowed", "POST only");
        }
        if !VERBS.contains(&verb) {
            return refuse(404, "not_found", "no such path");
        }
        let origin = header("Origin").unwrap_or_default();
        let host = header("Host").unwrap_or_default();
        if origin.is_empty() {
            return refuse(403, "permission_denied", "Origin required");
        }
        if !host_allowed(&host, port, names) || !origin_allowed(&origin, port, names) {
            return refuse(403, "permission_denied", "origin not allowed");
        }
        let local_host = LOCAL_NAMES.contains(&host_name(&host).as_str());
        let local_origin = origin
            .strip_prefix("http://")
            .is_some_and(|rest| LOCAL_NAMES.contains(&host_name(rest).as_str()));
        if local_host != local_origin || (!local_origin && !origin.starts_with("https://")) {
            return refuse(
                403,
                "permission_denied",
                "plain http is accepted on loopback only",
            );
        }
        let ctype = header("Content-Type").unwrap_or_default().to_lowercase();
        if !ctype.starts_with("application/json") {
            return refuse(
                415,
                "unsupported_media_type",
                "Content-Type must be application/json",
            );
        }
        let Some(token) = self.token() else {
            return refuse(
                403,
                "permission_denied",
                "CSRF token unavailable; restart the dashboard",
            );
        };
        if verb != "session" {
            let sent = header(CSRF_HEADER).unwrap_or_default();
            if sent.is_empty() || !ct_eq(sent.as_bytes(), token.as_bytes()) {
                return refuse(
                    403,
                    "permission_denied",
                    "CSRF token missing or stale; reload the page",
                );
            }
        }
        if content_length(header).is_none() {
            return refuse(
                413,
                "too_large",
                &format!("body over {MAX_BODY} bytes or bad Content-Length"),
            );
        }
        None
    }
}

/// `host_name(host)`: the name part of a Host header (no port, lower case).
fn host_name(host: &str) -> String {
    let h = crate::pystr::strip(host).to_lowercase();
    match h.split_once(':') {
        Some((name, port)) if !port.contains(':') => name.to_owned(),
        _ => h,
    }
}

/// `(headers.get("Content-Length") or "0").strip()` as a length: `None`
/// unless it is ASCII digits and at most [`MAX_BODY`].
pub fn content_length(header: &dyn Fn(&str) -> Option<String>) -> Option<usize> {
    let raw = header("Content-Length")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "0".to_owned());
    let raw = crate::pystr::strip(&raw);
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<usize>().ok().filter(|n| *n <= MAX_BODY)
}

/// `hmac.compare_digest(a, b)`: equal length and every byte equal, with no
/// early exit inside the byte loop.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
#[path = "csrf_tests.rs"]
mod tests;
