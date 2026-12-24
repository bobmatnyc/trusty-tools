//! Which asks the console forwards to the ask daemon as the owner's (#12453, #13070).
//!
//! Why: trusty-assistants lets only an owner-channel turn propose or grant a
//! write action (`ask/owner_turns.rs` `AskOrigin::is_owner_channel`). The
//! console must name that origin only for a request it can tie to the owner,
//! and never for one a client could forge. `tailscale serve` forwards to the
//! loopback listener, so a loopback request may come from any tailnet node.
//! The host's own node is untagged, so any local process that dials the
//! tailnet address carries the owner's whois; owner ruling Dkg adds a shared
//! secret that only the owner's gateway holds.
//! What: [`ask_origin`] is the one decision. It reads the listener mark the
//! console's own guard inserted ([`AdmittedBy`]), the owner settings the
//! operator configured ([`OwnerConfig`]), and one request header,
//! [`OWNER_TOKEN_HEADER`]. Owner means: admitted by the tailnet peer gate, an
//! untagged node, a whois login equal to the configured owner login, and a
//! header equal to the owner token file's content, compared in constant time.
//! Every other case is not owner: the ask still proceeds, as `chat` (#13140).
//! #12975: the owner's ask goes as `chat` plus the owner flag at protocol 5
//! ([`AskIdentity`]), which the daemon runs behind a per-action presence
//! check; `cli`, its typed-yes channel, is not a console value.
//! Test: `owner_origin_tests.rs` and `owner_token_tests.rs` beside this file.

use std::sync::Arc;

use axum::http::HeaderMap;

use super::owner_config::{OWNER_TOKEN_HEADER, OwnerConfig, OwnerSettings};
use super::{AskOrigin, MIN_PROTOCOL_VERSION, OWNER_PROTOCOL_VERSION};
use crate::server::AppState;
use crate::tailnet_peer::AdmittedBy;

/// What the owner token check found, for the per-ask log line; never the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnerToken {
    /// No owner config, or the listener or identity already ruled owner out.
    NotChecked,
    /// The owner's node sent no token header.
    Absent,
    /// The header did not equal the token, or was repeated or unreadable.
    Rejected,
    /// The token file is missing, unreadable, too open (any group or other
    /// bit) or malformed.
    Unavailable,
    /// The header equals the token.
    Accepted,
}

impl OwnerToken {
    /// The log label.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotChecked => "not_checked",
            Self::Absent => "absent",
            Self::Rejected => "rejected",
            Self::Unavailable => "unavailable",
            Self::Accepted => "accepted",
        }
    }
}

/// The three identities an ask can carry; private, so only this module
/// picks one (#12975).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// No origin and no flag.
    Unnamed,
    /// `chat`, no flag: every console ask not tied to the owner.
    Chat,
    /// `chat` plus the owner flag: the verified owner.
    Owner,
}

/// How an ask names itself to the daemon: its origin and the owner flag.
///
/// Why: #12975 — the daemon runs the verified owner's ask as `chat_owner`,
/// which needs a per-action presence proof to grant, only for `chat` plus
/// `owner_channel: true` at protocol 5; `cli` would grant on a typed yes
/// alone. A struct with open fields let crate code build `cli` plus the flag,
/// or the flag with no origin.
/// What: a closed type over three states. [`AskIdentity::UNNAMED`] is
/// `ask_socket`'s, with no origin; [`AskIdentity::CHAT`] is every non-owner
/// console ask; the owner state is private, so only [`ask_origin`]'s accept
/// arm names it (tests use a `cfg(test)` constant). There is no `Default`
/// and no constructor; the getters give the wire pair.
/// Test: `owner_token_tests::the_ask_identity_is_closed`,
/// `owner_token_tests::the_decision_table`,
/// `ask_tests::an_owner_request_is_sent_at_protocol_5`,
/// `owner_origin_tests::no_other_console_source_names_the_owner_identity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AskIdentity(Kind);

impl AskIdentity {
    /// No origin and no flag: the bytes `ask::ask_socket` has always sent.
    pub(crate) const UNNAMED: Self = Self(Kind::Unnamed);

    /// The console's non-owner channel (#13140).
    pub(crate) const CHAT: Self = Self(Kind::Chat);

    /// The verified owner (#12975); private, so only [`ask_origin`] names it.
    const OWNER: Self = Self(Kind::Owner);

    /// The owner identity, for tests only (#12975).
    #[cfg(test)]
    pub(crate) const OWNER_FOR_TESTS: Self = Self::OWNER;

    /// The request's `origin`: `chat` for the console's asks, none for
    /// [`AskIdentity::UNNAMED`]. Never `cli` (#12975).
    /// Test: `owner_token_tests::the_ask_identity_is_closed`.
    pub(crate) fn origin(self) -> Option<AskOrigin> {
        match self.0 {
            Kind::Unnamed => None,
            Kind::Chat | Kind::Owner => Some(AskOrigin::Chat),
        }
    }

    /// The request's `owner_channel`: `Some(true)` for the owner, else
    /// absent from the wire.
    /// Test: `ask_tests::an_owner_request_is_sent_at_protocol_5`.
    pub(crate) fn wire_owner_channel(self) -> Option<bool> {
        self.is_owner().then_some(true)
    }

    /// The lowest version this identity may be sent at:
    /// [`OWNER_PROTOCOL_VERSION`] for the owner, so a daemon without the
    /// flag refuses the ask instead of answering it as plain `chat`.
    /// Test: `ask_tests::an_owner_request_is_sent_at_protocol_5`,
    /// `owner_origin_tests::an_owner_ask_to_an_older_daemon_is_refused_not_answered_as_chat`.
    pub(crate) fn protocol_floor(self) -> u32 {
        if self.is_owner() {
            OWNER_PROTOCOL_VERSION
        } else {
            MIN_PROTOCOL_VERSION
        }
    }

    /// Whether this is the verified owner: `chat` plus the owner flag, the
    /// pair the daemon reads as `chat_owner`.
    /// Test: `owner_token_tests::the_ask_identity_is_closed`.
    pub(crate) fn is_owner(self) -> bool {
        self.0 == Kind::Owner
    }
}

/// The single [`OWNER_TOKEN_HEADER`] value; `Err` when repeated or not text.
fn presented_token(headers: &HeaderMap) -> Result<Option<&str>, ()> {
    let mut values = headers.get_all(OWNER_TOKEN_HEADER).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    first.to_str().map(Some).map_err(|_| ())
}

/// Whether `admitted` is the owner's own node, by whois login.
///
/// Why: #12453 controls 1 and 2 — the one identity check the ask's owner
/// origin and (#13133) the tailnet plan writes both use.
/// What: true only for [`AdmittedBy::Tailnet`] with a whois identity that is
/// untagged and whose login equals `owner_login` (trimmed, non-empty). No
/// login, a blank login, a failed or missing whois, loopback (serve traffic)
/// and an unmarked request are all false. Reads no header.
/// Test: `owner_token_tests::the_decision_table`,
/// `plan_writer_tests::a_plan_write_without_a_whois_identity_is_403_and_writes_nothing`.
pub(crate) fn is_owner_login(admitted: Option<&AdmittedBy>, owner_login: Option<&str>) -> bool {
    let Some(login) = owner_login.map(str::trim) else {
        return false;
    };
    matches!(
        admitted,
        Some(AdmittedBy::Tailnet { identity: Some(id), .. })
            if !login.is_empty() && !id.tagged && id.login == login
    )
}

/// The identity the console sends with an ask admitted as `admitted`, given
/// the configured `owner` and the request's `headers`.
///
/// Why: #12453 controls 1 and 2 and owner ruling Dkg — the console acts as the
/// owner only for the owner's own node AND the holder of the shared secret.
/// What: #12975: `chat` plus the owner flag ([`AskIdentity`]) only for
/// [`AdmittedBy::Tailnet`] with an untagged
/// whois identity whose login equals `owner.login`, and a single
/// [`OWNER_TOKEN_HEADER`] that equals the token in `owner.token_file`
/// (`trusty_common::console_token::load_from_path`: a regular file, no group
/// or other permission bit, 32 to 4096 visible ASCII bytes). The file is read
/// per ask, only once every other check passed, so a rotated secret needs no
/// restart. Any other case is [`AskIdentity::CHAT`] (#13140), with the
/// [`OwnerToken`] fact for the log. The origin is always `Some(Chat)`; no
/// request field or header other than the token header moves the flag.
/// Test: `owner_token_tests::the_decision_table`,
/// `owner_token_tests::the_token_file_must_be_usable`,
/// `owner_token_tests::every_console_ask_resolves_to_chat_never_none`,
/// `owner_origin_tests::the_owner_on_the_tailnet_with_the_token_is_forwarded_as_owner`,
/// `owner_origin_tests::a_non_owner_ask_is_forwarded_with_origin_chat`,
/// `owner_origin_tests::a_client_origin_or_surface_never_sets_the_forwarded_origin`.
pub(crate) fn ask_origin(
    admitted: Option<&AdmittedBy>,
    owner: Option<&OwnerConfig>,
    headers: &HeaderMap,
) -> (AskIdentity, OwnerToken) {
    // #13140: a non-owner ask names the console's non-owner channel.
    let not_owner = |token| (AskIdentity::CHAT, token);
    // #12453 controls 1 and 2, shared with the plan writes (#13133).
    let Some(owner) = owner.filter(|o| is_owner_login(admitted, Some(&o.login))) else {
        return not_owner(OwnerToken::NotChecked);
    };
    // #13070: the shared secret, from the owner's gateway only.
    let presented = match presented_token(headers) {
        Ok(Some(value)) => value,
        Ok(None) => return not_owner(OwnerToken::Absent),
        Err(()) => return not_owner(OwnerToken::Rejected),
    };
    let token = match trusty_common::console_token::load_from_path(&owner.token_file) {
        Ok(token) => token,
        Err(e) => {
            // The error names the path and the problem, never the content.
            tracing::warn!("assistants: owner token unavailable, ask is not the owner's: {e}");
            return not_owner(OwnerToken::Unavailable);
        }
    };
    if token.matches(presented) {
        // #12975: `chat` plus the flag, never `cli`: the daemon asks for presence.
        (AskIdentity::OWNER, OwnerToken::Accepted)
    } else {
        not_owner(OwnerToken::Rejected)
    }
}

/// Whether an ask forwarded as `identity` runs as the owner's.
///
/// Why: #13140 — a non-owner ask carries `chat`, so "has an origin" does not
/// mean "is the owner's"; #12975 — neither does `chat` alone.
/// What: true only for `chat` plus the owner flag, the pair the daemon reads
/// as `chat_owner`; the ask log line and the reply's `owner` field (#13193)
/// both read it.
/// Test: `owner_origin_tests::the_ask_log_line_marks_only_the_owner_ask_as_owner`,
/// `owner_origin_tests::a_non_owner_ask_is_forwarded_with_origin_chat`,
/// `owner_token_tests::the_ask_identity_is_closed`.
pub(crate) fn is_owner(identity: AskIdentity) -> bool {
    // #12975: the closed type holds the one owner state.
    identity.is_owner()
}

impl AppState {
    /// The configured owner settings, if any (#12453).
    pub(crate) fn assistants_owner(&self) -> Option<&OwnerConfig> {
        self.assistants_owner.as_deref()
    }

    /// Treat tailnet asks from the configured owner, carrying the owner token,
    /// as the owner's; `None` turns owner asks off. Production passes
    /// [`OwnerConfig::load`].
    /// Test: `owner_origin_tests::the_owner_on_the_tailnet_with_the_token_is_forwarded_as_owner`.
    #[must_use]
    pub fn with_assistants_owner(mut self, owner: Option<OwnerConfig>) -> Self {
        self.assistants_owner = owner.map(Arc::new);
        self
    }

    /// The owner login the tailnet plan writes trust (#13133); `None` turns
    /// tailnet plan writes off. Independent of the ask's owner config.
    /// Test: `plan_writer_tests::the_owner_login_alone_admits_tailnet_plan_writes`.
    #[must_use]
    pub fn with_assistants_plan_owner_login(mut self, login: Option<String>) -> Self {
        self.assistants_plan_owner_login = login.map(Arc::from);
        self
    }

    /// Both owner settings from one load: the ask config and the plan-write
    /// login (#13133). Production passes [`OwnerConfig::load_settings`].
    /// Test: `plan_writer_tests::the_owner_login_alone_admits_tailnet_plan_writes`.
    #[must_use]
    pub fn with_owner_settings(self, settings: OwnerSettings) -> Self {
        self.with_assistants_owner(settings.ask)
            .with_assistants_plan_owner_login(settings.plan_login)
    }
}
