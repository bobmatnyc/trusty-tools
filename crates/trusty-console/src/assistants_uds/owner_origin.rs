//! Which asks the console forwards to the ask daemon as the owner's (#12453).
//!
//! Why: trusty-assistants lets only an owner-channel turn propose or grant a
//! write action (`ask/owner_turns.rs` `AskOrigin::is_owner_channel`). The
//! console must name that origin only for a request it can tie to the owner,
//! and never for one a client could forge. `tailscale serve` forwards to the
//! loopback listener, so a loopback request may come from any tailnet node.
//! What: [`ask_origin`] is the one decision. It reads only the listener mark
//! the console's own guard inserted ([`AdmittedBy`]) and the owner login the
//! operator configured ([`OWNER_LOGIN_ENV`]); no header and no body field
//! reaches it. Owner means: admitted by the tailnet peer gate, an untagged
//! node, and a whois login equal to the configured owner login.
//! Test: `owner_origin_tests.rs` beside this file.

use std::sync::Arc;

use super::AskOrigin;
use crate::server::AppState;
use crate::tailnet_peer::AdmittedBy;

/// The environment variable naming the owner's Tailscale login, e.g.
/// `owner@example.com`. Unset or blank: no ask is ever the owner's.
pub const OWNER_LOGIN_ENV: &str = "TRUSTY_CONSOLE_OWNER_LOGIN";

/// `raw` trimmed, or `None` when it is absent or blank.
/// Test: `owner_origin_tests::an_unset_or_blank_owner_login_marks_nothing`.
pub fn owner_login_from(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The owner login [`OWNER_LOGIN_ENV`] configures, read once at startup.
pub fn owner_login_from_env() -> Option<String> {
    owner_login_from(std::env::var(OWNER_LOGIN_ENV).ok().as_deref())
}

/// The origin the console sends with an ask admitted as `admitted`, given
/// the configured `owner_login`.
///
/// Why: #12453 controls 1 and 2 — the console acts as the owner only for the
/// owner's own tailnet node; the loopback listener carries `tailscale serve`
/// traffic, where the whois gate never ran.
/// What: [`AskOrigin::Cli`] only for [`AdmittedBy::Tailnet`] with a whois
/// identity that is untagged and whose login equals a non-blank
/// `owner_login`. `None` for loopback, for no mark, for a missing identity,
/// and whenever `owner_login` is `None` or blank.
/// Test: `owner_origin_tests::the_owner_login_on_the_tailnet_is_forwarded_as_owner`,
/// `owner_origin_tests::another_tailnet_login_is_not_owner`,
/// `owner_origin_tests::a_loopback_ask_with_forged_owner_headers_is_not_owner`,
/// `owner_origin_tests::an_unset_or_blank_owner_login_marks_nothing`,
/// `owner_origin_tests::the_decision_table`.
pub(crate) fn ask_origin(
    admitted: Option<&AdmittedBy>,
    owner_login: Option<&str>,
) -> Option<AskOrigin> {
    // #12453 control 1: no configured owner login, no owner.
    let owner = owner_login.map(str::trim).filter(|s| !s.is_empty())?;
    match admitted {
        // #12453 control 2: serve traffic arrives here; never the owner.
        Some(AdmittedBy::Loopback) | None => None,
        // #12453 control 1: the whois-verified login must be the owner's.
        Some(AdmittedBy::Tailnet {
            identity: Some(id), ..
        }) if !id.tagged && id.login == owner => Some(AskOrigin::Cli),
        Some(AdmittedBy::Tailnet { .. }) => None,
    }
}

impl AppState {
    /// The configured owner login, if any (#12453).
    pub(crate) fn assistants_owner_login(&self) -> Option<&str> {
        self.assistants_owner_login.as_deref()
    }

    /// Treat tailnet asks from `login` as the owner's; `None` or blank turns
    /// owner asks off. Production passes [`owner_login_from_env`].
    /// Test: `owner_origin_tests::the_owner_login_on_the_tailnet_is_forwarded_as_owner`.
    #[must_use]
    pub fn with_assistants_owner_login(mut self, login: Option<String>) -> Self {
        self.assistants_owner_login = owner_login_from(login.as_deref()).map(Arc::from);
        self
    }
}
