//! The console's presence approval page and its bridge to tm (#13963 slice 1).
//!
//! Why: the owner approves a device-presence request (a Claude action or a
//! `computer_grant`) with an enrolled passkey. WebAuthn needs a secure
//! origin, and the console's only https path is `tailscale serve` fronting
//! the loopback listener, so these routes serve that path and nothing else.
//! tm holds the challenges and the passkeys; the browser cannot dial its
//! socket, so each `POST /api/presence/<verb>` becomes one `mpm.presence.*`
//! call.
//! What: [`PresenceBridge`], the shared state (the dial and a per-launch CSRF
//! token); [`router`], the page and the six verb routes behind
//! [`guard::guard`], which admits only a client socket of this user or root
//! (the tailscaled that `tailscale serve` runs; [`peer_uid`]). Declared
//! from `server/mod.rs` because `lib.rs` is at its SLOC budget.
//! Test: `tests.rs` beside this module; `tests/presence_ui_mount.rs`.

pub mod dial;
pub mod guard;
pub mod peer_uid;
pub mod routes;

#[cfg(test)]
mod tests;

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::routing::any;

use crate::secrets_uds::CsrfToken;
use dial::PresenceDial;

/// The header every presence `POST` must carry the page's token in.
pub const CSRF_HEADER: &str = "x-trusty-presence-csrf";
/// The largest request body a presence route reads, in bytes.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// The page path; the only route a `GET` may reach.
pub const PAGE_PATH: &str = "/tools/presence/";
/// Every page-side path starts with this; only `GET` reaches them.
pub const PAGE_PREFIX: &str = "/tools/presence";
/// The tailnet login header that `tailscale serve` sets. A local process of
/// this user or root can still forge it on the raw loopback socket (#13963).
pub const USER_LOGIN_HEADER: &str = "tailscale-user-login";
/// What every route answers off the https `tailscale serve` path.
pub const NEEDS_HTTPS: &str =
    "device approval needs https; run tailscale serve and set [presence] rp_origin";

/// The presence page's shared state.
///
/// Why: one token per console launch, minted once, so the page can prove it
/// was served by this console.
/// What: `token` is `None` when the OS random source failed; every `POST`
/// is then refused (fail closed). `uid_of` reads a client socket's owner
/// uid from the kernel's socket table, once per request (#13963).
pub struct PresenceBridge {
    dial: PresenceDial,
    token: Option<CsrfToken>,
    uid_of: peer_uid::UidOf,
}

impl fmt::Debug for PresenceBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PresenceBridge")
            .field("dial", &self.dial)
            .field("token", &self.token.is_some())
            .finish()
    }
}

impl Default for PresenceBridge {
    fn default() -> Self {
        Self::new(PresenceDial::default())
    }
}

impl PresenceBridge {
    /// A bridge dialling `dial`, with a freshly minted token.
    pub fn new(dial: PresenceDial) -> Self {
        let token = CsrfToken::mint()
            .inspect_err(|e| tracing::warn!("presence page disabled: {e}"))
            .ok();
        Self {
            dial,
            token,
            uid_of: peer_uid::uid_of_client,
        }
    }

    /// A bridge dialling tm at `socket` instead of its resolved socket (tests).
    pub fn with_socket(socket: PathBuf) -> Self {
        Self::new(PresenceDial::at(socket))
    }

    pub(crate) fn token(&self) -> Option<&CsrfToken> {
        self.token.as_ref()
    }

    /// Read client socket owners with `uid_of` instead of the kernel (tests).
    #[cfg(test)]
    pub(crate) fn with_uid_of(mut self, uid_of: peer_uid::UidOf) -> Self {
        self.uid_of = uid_of;
        self
    }

    pub(crate) fn uid_of(&self) -> peer_uid::UidOf {
        self.uid_of
    }

    pub(crate) fn dial(&self) -> &PresenceDial {
        &self.dial
    }
}

/// What the guard needs from the console's state, read once per router.
///
/// What: the bridge and the configured login (`assistants.owner_login`, from
/// the ask config or the plan-write login) that the tailnet login header
/// `tailscale serve` sets must name; `None` refuses every route. The header
/// is forgeable by a local process of this user or root, so it is not an
/// owner check (#13963).
#[derive(Clone)]
pub struct PresenceState {
    pub(crate) bridge: Arc<PresenceBridge>,
    pub(crate) login: Option<Arc<str>>,
}

impl crate::server::AppState {
    /// Serve the presence routes through `bridge` (#13963).
    #[must_use]
    pub fn with_presence(mut self, bridge: PresenceBridge) -> Self {
        self.presence = Arc::new(bridge);
        self
    }

    /// The presence routes' state: the bridge and the configured login.
    pub(crate) fn presence_state(&self) -> PresenceState {
        let login = self
            .assistants_owner()
            .map(|owner| Arc::from(owner.login.as_str()))
            .or_else(|| self.assistants_plan_owner_login.clone());
        PresenceState {
            bridge: Arc::clone(&self.presence),
            login,
        }
    }
}

/// Every `/tools/presence*` and `/api/presence*` route, behind the guard.
///
/// Why: merged after the console's write-origin guard, as the secrets
/// bridge is, so the presence guard is the one that decides.
/// What: the page, six verbs, and a catch-all (404) so no `/api/presence/*`
/// path falls through to the generic proxy. Every route takes any method;
/// the guard answers the wrong ones.
/// Test: `routes_dial_the_literal_method_names`,
/// `unknown_presence_paths_never_dial`.
pub fn router(state: PresenceState) -> Router {
    let verb = |v: dial::Verb| {
        any(move |State(s): State<PresenceState>, req: Request| routes::call(s, v, req))
    };
    Router::new()
        .route(PAGE_PREFIX, any(routes::redirect))
        .route(PAGE_PATH, any(routes::page))
        .route("/api/presence/status", verb(dial::Verb::Status))
        .route("/api/presence/pending", verb(dial::Verb::Pending))
        .route("/api/presence/enrol/begin", verb(dial::Verb::EnrolBegin))
        .route("/api/presence/enrol/finish", verb(dial::Verb::EnrolFinish))
        .route("/api/presence/approve", verb(dial::Verb::Approve))
        .route("/api/presence/verify", verb(dial::Verb::Verify))
        .route("/api/presence", any(routes::unknown))
        .route("/api/presence/{*rest}", any(routes::unknown))
        .route("/tools/presence/{*rest}", any(routes::unknown))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            guard::guard,
        ))
        .with_state(state)
}
