//! The one shared device-code sign-in (Db3).
//!
//! Why: when the sign-in lapses an assistant may start the sign-in prompt,
//! and only the owner approves it (ruling Dhx). Two assistants lapsing at
//! once must show the owner one code. Nothing here needs a model call.
//! What: [`SignInKeeper::run_flow`] runs the flow a lapse claimed on the
//! board: reuse a live client registration from the cache or register one,
//! start the device authorization, record the code on the board, send it to
//! the owner ([`Notice::DeviceCode`]), then poll at AWS's interval (5 s
//! more after a slow-down) until the token comes (written 0600: signed in),
//! the owner refuses (`Refused`), the code expires (`Expired`), or a call
//! fails (`Failed`). It then settles the board: the flow is cleared; signed
//! in clears the lapse; refused or expired marks the lapse declined, so no
//! assistant starts another flow in it; failed changes nothing else, so the
//! next ask may claim a new flow. A flow that showed a code ends with one
//! notice of how it ended. [`SignInKeeper::start_by_owner`] is the owner's
//! own start, which shows the live flow's code instead of starting a second.
//! Test: `super::tests::keeper_tests` (refusal, expiry, recovery).

use std::sync::Arc;

use chrono::Duration;

use super::SignInError;
use super::board::PendingFlow;
use super::channel::{FlowOutcome, Notice};
use super::keeper::{CLAIM_SECS, SignInKeeper};
use super::oidc::{OidcError, Registration};
use super::token_cache::{self, CachedToken};

/// Transient poll failures tolerated in a row before the flow fails.
pub const MAX_TRANSIENT: u32 = 5;

/// The longest wait between polls. Why: #15016 — the server's `interval` is
/// unbounded, and a huge one kept the flow in flight so the daemon never went
/// idle; real servers send 1 to 5 s (RFC 8628 §3.5 default 5, +5 per
/// slow_down), so 60 s is never reached in practice.
pub const MAX_POLL_INTERVAL_SECS: u64 = 60;

/// A registration this close to expiry is not reused.
const REGISTRATION_SLACK_HOURS: i64 = 1;

/// What the owner's own start did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerStart {
    /// A flow was already pending; its code and page.
    Pending(PendingFlow),
    /// A flow ran here and ended so.
    Ran(FlowOutcome),
}

impl SignInKeeper {
    /// Run the flow claimed for `lapse`, then settle the board.
    ///
    /// Test: `super::tests::keeper_tests::a_refused_device_code_leaves_the_sign_in_needed`,
    /// `super::tests::keeper_tests::an_expired_device_code_is_declined_once`,
    /// `super::tests::keeper_tests::an_approved_sign_in_recovers_and_calls_pass`,
    /// `super::tests::keeper_tests::a_failed_cache_write_does_not_sign_in`.
    pub async fn run_flow(&self, lapse: u64) -> Result<FlowOutcome, SignInError> {
        let mut shown = false;
        let result = self.flow_steps(lapse, &mut shown).await;
        let outcome = match &result {
            Ok(outcome) => *outcome,
            Err(e) => {
                tracing::warn!(error = %e, "AWS sign-in: the device-code flow failed");
                FlowOutcome::Failed
            }
        };
        let now = self.clock.now();
        let pid = std::process::id();
        self.board.update(|b| {
            if b.flow
                .as_ref()
                .is_some_and(|f| f.lapse == lapse && f.pid == pid)
            {
                b.flow = None;
            }
            b.last_outcome = Some(outcome);
            match outcome {
                FlowOutcome::SignedIn => {
                    b.lapsed = false;
                    b.lapse_reason = None;
                    b.signed_in_at = Some(now);
                    b.soon_notified_for = None;
                    b.rejected_expiry = None;
                }
                FlowOutcome::Refused | FlowOutcome::Expired => {
                    b.declined_lapse = b.declined_lapse.max(lapse);
                }
                FlowOutcome::Failed => {}
            }
        })?;
        if shown {
            let session = self.session.name.clone();
            let notice = match outcome {
                FlowOutcome::SignedIn => Notice::SignedIn { session },
                outcome => Notice::FlowEnded { session, outcome },
            };
            if let Err(e) = self.channel.send(&notice).await {
                tracing::warn!(error = %e, "AWS sign-in: the flow-end notice was not delivered");
            }
        }
        result
    }

    /// Steps of [`Self::run_flow`]; `shown` turns true once the code is sent.
    async fn flow_steps(&self, lapse: u64, shown: &mut bool) -> Result<FlowOutcome, SignInError> {
        let session = &self.session;
        let now = self.clock.now();
        let slack = now + Duration::hours(REGISTRATION_SLACK_HOURS);
        let cached = self.read_token()?;
        let registration = match cached.as_ref().and_then(|t| t.registration(slack)) {
            Some(registration) => registration,
            None => {
                self.oidc
                    .register_client(&session.region, &session.scopes)
                    .await?
            }
        };
        let start = self
            .oidc
            .start_device_authorization(&session.region, &registration, &session.start_url)
            .await?;
        // #14805: an out-of-range `expires_in` is refused, never a panic.
        let expires_at = token_cache::expiry_after(now, start.expires_in.max(1))?;
        let page = start
            .verification_uri_complete
            .clone()
            .unwrap_or_else(|| start.verification_uri.clone());
        let pid = std::process::id();
        let recorded = PendingFlow {
            pid,
            lapse,
            user_code: Some(start.user_code.clone()),
            verification_uri: Some(page.clone()),
            expires_at,
        };
        self.board.update(|b| b.flow = Some(recorded))?;
        self.channel
            .send(&Notice::DeviceCode {
                session: session.name.clone(),
                verification_uri: page,
                user_code: start.user_code.clone(),
                expires_at,
            })
            .await?;
        *shown = true;
        // #15016: a server interval past the bound is clamped to it.
        let mut interval = u64::try_from(start.interval.max(1))
            .unwrap_or(5)
            .min(MAX_POLL_INTERVAL_SECS);
        let mut transient = 0;
        loop {
            // #15016: never sleep past the code's expiry, whatever the interval.
            let left = u64::try_from((expires_at - self.clock.now()).num_seconds()).unwrap_or(0);
            self.sleeper.sleep(interval.min(left.max(1))).await;
            if self.clock.now() >= expires_at {
                return Ok(FlowOutcome::Expired);
            }
            let polled = self
                .oidc
                .create_token_device(&session.region, &registration, &start.device_code)
                .await;
            match polled {
                Ok(grant) => {
                    let token = CachedToken {
                        access_token: grant.access_token,
                        // #14805: refused when out of range; no token is written.
                        expires_at: token_cache::expiry_after(self.clock.now(), grant.expires_in)?,
                        refresh_token: grant.refresh_token,
                        ..self.token_shell(&registration)
                    };
                    self.write_token(&token)?;
                    return Ok(FlowOutcome::SignedIn);
                }
                Err(OidcError::AuthorizationPending) => transient = 0,
                // #15016: RFC 8628 §3.5 adds 5 s per slow_down, up to the bound.
                Err(OidcError::SlowDown) => {
                    interval = interval.saturating_add(5).min(MAX_POLL_INTERVAL_SECS);
                }
                Err(OidcError::AccessDenied) => return Ok(FlowOutcome::Refused),
                Err(OidcError::ExpiredToken) => return Ok(FlowOutcome::Expired),
                Err(OidcError::Transport(_)) if transient < MAX_TRANSIENT => transient += 1,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// The registration and session fields of a token written by a flow.
    fn token_shell(&self, registration: &Registration) -> CachedToken {
        CachedToken {
            access_token: String::new(),
            expires_at: self.clock.now(),
            refresh_token: None,
            client_id: Some(registration.client_id.clone()),
            client_secret: Some(registration.client_secret.clone()),
            registration_expires_at: Some(registration.expires_at),
            region: Some(self.session.region.clone()),
            start_url: Some(self.session.start_url.clone()),
        }
    }

    /// The owner's own start: show the pending flow, or run one here.
    ///
    /// What: under the board lock, a live flow is returned as it is;
    /// otherwise this process claims a flow for the current lapse (counting
    /// a lapse when the sign-in was valid) and runs it to its end.
    /// Test: `super::tests::keeper_tests::the_owner_start_shows_the_pending_code`.
    pub async fn start_by_owner(self: &Arc<Self>) -> Result<OwnerStart, SignInError> {
        let now = self.clock.now();
        let pid = std::process::id();
        let claimed = self.board.update(|b| {
            if b.flow_live(now) {
                return Err(b.flow.clone());
            }
            b.record_lapse("the owner started a new sign-in");
            b.notified_lapse = b.lapse;
            b.flow = Some(PendingFlow {
                pid,
                lapse: b.lapse,
                user_code: None,
                verification_uri: None,
                expires_at: now + Duration::seconds(CLAIM_SECS),
            });
            Ok(b.lapse)
        })?;
        match claimed {
            Ok(lapse) => self.run_flow(lapse).await.map(OwnerStart::Ran),
            Err(Some(flow)) => Ok(OwnerStart::Pending(flow)),
            Err(None) => Err(SignInError::Cache {
                path: self.board.dir().to_path_buf(),
                reason: "a live flow has no record".into(),
            }),
        }
    }
}
