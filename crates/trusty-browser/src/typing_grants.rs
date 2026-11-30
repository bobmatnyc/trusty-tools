//! Owner grants to type into secret fields, one per profile and exact origin (#12246).
//!
//! Why: typing into a password, new-password or one-time-code field is refused
//! unless the owner granted it for the field's site (owner ruling 2026-11-30
//! 03:26Z, "Allow with an owner grant"). Only a click in the extension popup can
//! create a grant; the agent socket, the operator socket and MCP have no verb for it.
//! What: [`State`] holds the grants in memory only, never in the grant store. The
//! popup ops in [`POPUP_OPS`] reach [`Core::typing_request`] on `enrollment.sock`
//! with the enrolled credential. [`Core::typing_args`] adds `secret_origins` to a
//! typing op's worker command while the profile holds a grant; the worker refuses
//! `NotTypable` for a secret field whose own document's origin is not listed.
//! [`Core::end_typing`] clears a profile's grants when its last standing grant ends
//! (Disconnect, revoke, browser restart, unpair).
//! Test: `a_secret_field_types_only_under_an_owner_typing_grant`,
//! `no_agent_or_operator_request_creates_a_typing_grant` in `tests/parity_pages.rs`;
//! `sites_are_exact_origins` below.

use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::broker::{Core, Inner};
use crate::entropy::token_hex;
use crate::pairing::{self, Route};
use crate::pyjson::Json;
use crate::refusal::{Refusal, request_string};

/// Popup ops on `enrollment.sock`; no other socket accepts them.
pub const POPUP_OPS: &[&str] = &[
    "typing_grant",
    "typing_grants",
    "revoke_typing_grant",
    "revoke_typing_grants",
];

/// Page ops whose worker command carries `secret_origins` while a grant exists.
pub const TYPING_OPS: &[&str] = &["page_type", "page_press", "page_type_at"];

/// One typing grant.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TypingGrant {
    /// `t-` + 12 hex.
    pub ident: String,
    /// Profile id.
    pub profile: String,
    /// Exact origin: scheme, host and a non-default port.
    pub site: String,
}

/// The typing grants; lives on `Core`, so the public `Inner` gains no field.
#[derive(Default)]
pub(crate) struct State {
    grants: Mutex<Vec<TypingGrant>>,
}

impl State {
    fn all(&self) -> MutexGuard<'_, Vec<TypingGrant>> {
        self.grants.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The profile's grants, in creation order.
    pub(crate) fn of(&self, profile: &str) -> Vec<TypingGrant> {
        self.all()
            .iter()
            .filter(|g| g.profile == profile)
            .cloned()
            .collect()
    }
}

/// The exact origin of `site`, normalized as `URL.origin` writes it, else `None`.
///
/// Why: a grant names one site and must match the origin the worker reads from
/// the field's own document byte for byte. What: `https://host[:port]`, or
/// `http://127.0.0.1[:port]` (the navigation floor); lowercase host of
/// `[a-z0-9.-]`, a port of 1-65535 dropped when it is the scheme default, and
/// no userinfo, path, query or fragment. Anything else, `null` included, is `None`.
/// Test: `sites_are_exact_origins`.
pub fn site(site: &str) -> Option<String> {
    let (scheme, rest) = site.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    let host = host.to_ascii_lowercase();
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    let default = match scheme.as_str() {
        "https" => 443,
        "http" if host == "127.0.0.1" => 80,
        _ => return None,
    };
    let port = match port {
        None => None,
        Some(p) if !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) => {
            let n: u32 = p.parse().ok()?;
            if n == 0 || n > 65535 {
                return None;
            }
            (n != default).then_some(n)
        }
        Some(_) => return None,
    };
    if !host_ok {
        return None;
    }
    Some(match port {
        Some(n) => format!("{scheme}://{host}:{n}"),
        None => format!("{scheme}://{host}"),
    })
}

fn listing(grants: &[TypingGrant]) -> Json {
    Json::Array(
        grants
            .iter()
            .map(|g| {
                Json::object([
                    ("grant", Json::from(g.ident.as_str())),
                    ("site", Json::from(g.site.as_str())),
                ])
            })
            .collect(),
    )
}

fn ok_with(key: &str, value: Json) -> Json {
    Json::object([("ok", Json::Bool(true)), (key, value)])
}

impl Core {
    /// The popup's typing-grant ops inside one enrolled credential's profile.
    ///
    /// Why: the owner's popup click is the one path a same-uid agent cannot drive
    /// (owner ruling 2026-11-30 03:26Z; Architect defaults 03:40Z).
    /// What: `rest` is the request without its credential. `typing_grant` with
    /// `site` needs the profile's live Connect grant (`NotConnected`), reuses the
    /// site's grant or writes the fail-closed `typing_grant` line before creating
    /// one; `typing_grants` lists; `revoke_typing_grant` (`grant`) and
    /// `revoke_typing_grants` end them with a best-effort `typing_revoke` line.
    /// Any other key set is `InvalidRequest`.
    /// Test: `a_secret_field_types_only_under_an_owner_typing_grant`.
    pub fn typing_request(
        &self,
        inner: &Inner,
        route: &Route,
        rest: &Json,
    ) -> Result<Json, Refusal> {
        let profile = route.profile.as_str();
        let op = rest.get("op").and_then(Json::as_str).unwrap_or("");
        match op {
            "typing_grant" if pairing::key_set_is(rest, &["op", "site"]) => {
                let wanted = request_string(rest, "site")?;
                let site = site(wanted).ok_or_else(|| Refusal::new("InvalidRequest"))?;
                if !inner
                    .grants
                    .iter()
                    .any(|g| g.active && g.route.profile == profile)
                {
                    return Err(Refusal::new("NotConnected"));
                }
                let mut all = self.typing.all();
                if let Some(g) = all.iter().find(|g| g.profile == profile && g.site == site) {
                    return Ok(created(g));
                }
                let fields = [
                    ("profile", Some(Json::from(profile))),
                    ("site", Some(Json::from(site.as_str()))),
                    ("outcome", Some(Json::from("ok"))),
                ];
                self.record("typing_grant", &fields)?;
                let grant = TypingGrant {
                    ident: format!("t-{}", token_hex(&*self.entropy, 6)),
                    profile: profile.to_owned(),
                    site,
                };
                let reply = created(&grant);
                all.push(grant);
                Ok(reply)
            }
            "typing_grants" if pairing::key_set_is(rest, &["op"]) => {
                Ok(ok_with("grants", listing(&self.typing.of(profile))))
            }
            "revoke_typing_grant" if pairing::key_set_is(rest, &["op", "grant"]) => {
                let wanted = request_string(rest, "grant")?;
                let found = self
                    .typing
                    .of(profile)
                    .into_iter()
                    .any(|g| g.ident == wanted);
                if !found {
                    return Ok(Refusal::new("UnknownGrant").response());
                }
                let n =
                    self.end_typing_where(|g| g.profile == profile && g.ident == wanted, "revoked");
                Ok(ok_with("revoked", Json::Int(n as i64)))
            }
            "revoke_typing_grants" if pairing::key_set_is(rest, &["op"]) => {
                let n = self.end_typing(profile, "revoked");
                Ok(ok_with("revoked", Json::Int(n as i64)))
            }
            _ => Err(Refusal::new("InvalidRequest")),
        }
    }

    /// End every typing grant of `profile`; returns how many ended.
    pub(crate) fn end_typing(&self, profile: &str, reason: &str) -> usize {
        self.end_typing_where(|g| g.profile == profile, reason)
    }

    fn end_typing_where(&self, pick: impl Fn(&TypingGrant) -> bool, reason: &str) -> usize {
        let ended: Vec<TypingGrant> = {
            let mut all = self.typing.all();
            let (gone, kept): (Vec<TypingGrant>, Vec<TypingGrant>) =
                all.drain(..).partition(|g| pick(g));
            *all = kept;
            gone
        };
        for g in &ended {
            let fields = [
                ("profile", Some(Json::from(g.profile.as_str()))),
                ("site", Some(Json::from(g.site.as_str()))),
                ("reason", Some(Json::from(reason))),
                ("outcome", Some(Json::from("ok"))),
            ];
            self.audit.best_effort("typing_revoke", &fields);
        }
        ended.len()
    }

    /// The `secret_origins` argument of a typing op, or `None` (no grant, or another op).
    ///
    /// Why: the worker classifies the field at action time and needs the granted
    /// origins; a profile with none sends the same command bytes as before #12246.
    /// What: for [`TYPING_OPS`] only, the profile's granted sites in creation order.
    /// Test: `a_secret_field_types_only_under_an_owner_typing_grant`.
    pub(crate) fn typing_args(&self, profile: &str, op: &str) -> Option<Json> {
        if !TYPING_OPS.contains(&op) {
            return None;
        }
        let sites: Vec<Json> = self
            .typing
            .of(profile)
            .into_iter()
            .map(|g| Json::from(g.site))
            .collect();
        (!sites.is_empty()).then_some(Json::Array(sites))
    }
}

fn created(g: &TypingGrant) -> Json {
    Json::object([
        ("ok", Json::Bool(true)),
        ("grant", Json::from(g.ident.as_str())),
        ("site", Json::from(g.site.as_str())),
    ])
}

#[cfg(test)]
mod tests {
    use super::site;

    #[test]
    fn sites_are_exact_origins() {
        let cases = [
            ("https://Example.TEST", Some("https://example.test")),
            ("https://example.test:443", Some("https://example.test")),
            (
                "https://example.test:8443",
                Some("https://example.test:8443"),
            ),
            ("http://127.0.0.1:8080", Some("http://127.0.0.1:8080")),
            ("http://127.0.0.1:80", Some("http://127.0.0.1")),
            ("http://example.test", None),
            ("https://example.test/", None),
            ("https://user@example.test", None),
            ("https://example.test:0", None),
            ("https://example.test:70000", None),
            ("https://", None),
            ("null", None),
            ("file:///etc", None),
        ];
        for (given, want) in cases {
            assert_eq!(site(given).as_deref(), want, "{given}");
        }
    }
}
