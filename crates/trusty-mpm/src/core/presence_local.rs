//! The Studio's local presence check (re-export facade).
//!
//! Why: #12975 moved the module into [`trusty_common::presence_local`] so
//! another crate can run the same Touch ID / password check. Every
//! `crate::core::presence_local::…` path in trusty-mpm keeps resolving here.
//! What: re-exports [`Authenticator`], [`PresenceOutcome`],
//! [`LocalAuthenticator`], [`headless_reason`] and [`PROMPT_TIMEOUT`].
//! Test: the moved unit tests live in `trusty_common::presence_local`;
//! trusty-mpm's callers resolve through this path in
//! `presence_local_grants_the_bound_architect_8878`.
pub use trusty_common::presence_local::{
    Authenticator, LocalAuthenticator, PROMPT_TIMEOUT, PresenceOutcome, headless_reason,
};
