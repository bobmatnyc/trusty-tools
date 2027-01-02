//! Keeps the assistants' SSO token fresh, and turns a lapse into one notice
//! or one device-code flow (Db3).
//!
//! Why: the SDK refreshes the token itself within 5 minutes of expiry, once
//! per credential provider, so two assistants would race one refresh token.
//! ta refreshes first, [`REFRESH_MARGIN_SECS`] before expiry, under one lock,
//! so the SDK always finds a fresh token. When no refresh is possible the
//! sign-in has lapsed: every assistant must answer "sign-in needed" with no
//! model call, and the owner must get one prompt.
//! What: [`SignInKeeper::ensure_fresh`] reads the cache; a usable token is
//! [`Freshness::Fresh`]. Otherwise it takes the board's refresh lock, reads
//! again (another holder may have refreshed), and refreshes, writing the new
//! token. A refresh refused because the session ended, an expired token that
//! cannot be refreshed, a missing token, or a token AWS refused
//! ([`SignInKeeper::note_call_failure`]) is a lapse: the board records it
//! once, and by `self_start` nothing happens (`off`), one notice goes out
//! (`notify`), or one device-code flow starts (`start-device-code`, see
//! [`super::flow`]). A refresh that fails in transit leaves every state as
//! it was. A failed notice is taken back on the board, so the next ask sends
//! it again.
//! Test: `super::tests::keeper_tests`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use tokio::task::JoinHandle;

use super::SignInError;
use super::aws_files::SsoSession;
use super::board::{Board, BoardStore, PendingFlow};
use super::channel::{FlowOutcome, Notice, OwnerChannel};
use super::flights::Flights;
use super::isolation;
use super::oidc::{OidcError, SsoOidc};
use super::settings::{EXPIRES_SOON_HOURS, SelfStart};
use super::token_cache::{self, CachedToken};

/// ta refreshes this many seconds before expiry; the SDK's own margin is 300.
pub const REFRESH_MARGIN_SECS: i64 = 600;

/// How long a flow claim holds before AWS answers the start.
pub const CLAIM_SECS: i64 = 120;

/// The time now; a seam so tests set the clock.
pub trait Clock: Send + Sync {
    /// Now, UTC.
    fn now(&self) -> DateTime<Utc>;
}

/// The system clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Waits between polls; a seam so tests do not sleep.
#[async_trait]
pub trait Sleeper: Send + Sync {
    /// Wait `secs` seconds.
    async fn sleep(&self, secs: u64);
}

/// The tokio timer.
pub struct TokioSleeper;

#[async_trait]
impl Sleeper for TokioSleeper {
    async fn sleep(&self, secs: u64) {
        tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
    }
}

/// Whether a Bedrock call may go now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Freshness {
    /// The cached token is usable until `expires_at`.
    Fresh { expires_at: DateTime<Utc> },
    /// The sign-in has lapsed; a person must sign in.
    SignInNeeded { reason: String },
}

/// What a lapse leads to, decided under the board lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LapseAction {
    Nothing,
    Notify(u64),
    StartFlow(u64),
}

/// The keeper of one sign-in; one per process, shared by every assistant.
pub struct SignInKeeper {
    /// The session the chain ends at.
    pub session: SsoSession,
    /// The session's token cache file.
    pub cache_file: PathBuf,
    /// What an assistant may start on its own.
    pub self_start: SelfStart,
    /// The expected sign-in length, for the "expires soon" notice.
    pub session_hours: u32,
    /// The shared record.
    pub board: BoardStore,
    /// The SSO-OIDC calls.
    pub oidc: Arc<dyn SsoOidc>,
    /// Where notices go.
    pub channel: Arc<dyn OwnerChannel>,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// The poll timer.
    pub sleeper: Arc<dyn Sleeper>,
    /// The flows running in this process; the daemon stays while one runs.
    pub flights: Arc<Flights>,
    /// The last flow this process started, for a test or the CLI to await.
    pub(crate) last_flow: Mutex<Option<JoinHandle<Result<FlowOutcome, SignInError>>>>,
}

impl SignInKeeper {
    /// Whether `token` can sign a call at `now`.
    fn usable(token: &CachedToken, board: &Board, now: DateTime<Utc>) -> bool {
        token.expires_at > now && board.rejected_expiry != Some(token.expires_at)
    }

    /// Whether `token` is usable past the refresh margin.
    fn fresh_enough(token: &CachedToken, board: &Board, now: DateTime<Utc>) -> bool {
        Self::usable(token, board, now + Duration::seconds(REFRESH_MARGIN_SECS))
    }

    /// Refresh when due, or record a lapse; see the module doc.
    ///
    /// Test: `super::tests::keeper_tests::a_token_near_expiry_is_refreshed_before_the_sdk_would`,
    /// `super::tests::keeper_tests::two_assistants_make_one_refresh`,
    /// `super::tests::keeper_tests::an_ended_session_is_sign_in_needed_with_one_notice`,
    /// `super::tests::keeper_tests::a_refresh_lost_in_transit_changes_no_state`,
    /// `super::tests::keeper_tests::a_server_error_on_refresh_keeps_the_token`.
    pub async fn ensure_fresh(self: &Arc<Self>) -> Result<Freshness, SignInError> {
        let now = self.clock.now();
        let board = self.board.read()?;
        if let Some(token) = self.read_token()?
            && Self::fresh_enough(&token, &board, now)
        {
            return self.valid(token.expires_at).await;
        }
        let _guard = self.board.refresh_lock().await?;
        let now = self.clock.now();
        let board = self.board.read()?;
        let Some(token) = self.read_token()? else {
            return self.lapse("no sign-in is cached").await;
        };
        if Self::fresh_enough(&token, &board, now) {
            return self.valid(token.expires_at).await;
        }
        // A token already refused stays refused until a new sign-in: no
        // refresh per ask while the sign-in is lapsed.
        if board.lapsed && board.rejected_expiry == Some(token.expires_at) {
            let reason = board
                .lapse_reason
                .unwrap_or_else(|| "the sign-in has lapsed".into());
            return self.lapse(&reason).await;
        }
        let (Some(registration), Some(refresh_token)) =
            (token.registration(now), token.refresh_token.clone())
        else {
            if Self::usable(&token, &board, now) {
                return self.valid(token.expires_at).await;
            }
            return self
                .lapse("the sign-in has expired and cannot be refreshed")
                .await;
        };
        let refreshed = self
            .oidc
            .refresh(&self.session.region, &registration, &refresh_token)
            .await;
        match refreshed {
            Ok(grant) => {
                // #14805: an out-of-range `expires_in` is refused, never a panic.
                let new = token.refreshed(grant, now)?;
                self.write_token(&new)?;
                tracing::info!("AWS sign-in: token refreshed ahead of expiry");
                self.valid(new.expires_at).await
            }
            // Only a definite end (`invalid_grant`, `expired_token`) is a lapse
            // while the token is still valid; a server error never is.
            Err(e) if e.ends_session() => {
                self.board
                    .update(|b| b.rejected_expiry = Some(token.expires_at))?;
                self.lapse("the sign-in session has ended").await
            }
            Err(e) if Self::usable(&token, &board, now) => {
                tracing::warn!(error = %e, "AWS sign-in: refresh failed; the current token is still valid");
                self.valid(token.expires_at).await
            }
            Err(e @ (OidcError::Transport(_) | OidcError::Malformed)) => Err(SignInError::Oidc(e)),
            // The token has expired and the refresh was refused outright.
            Err(_) => {
                self.board
                    .update(|b| b.rejected_expiry = Some(token.expires_at))?;
                self.lapse("the sign-in has expired and its refresh was refused")
                    .await
            }
        }
    }

    /// AWS refused the cached token on a call: it is not usable again, and
    /// the sign-in has lapsed.
    /// Test: `super::tests::gate_tests::an_sdk_sso_failure_lapses_once`.
    pub async fn note_call_failure(
        self: &Arc<Self>,
        reason: &str,
    ) -> Result<Freshness, SignInError> {
        if let Some(token) = self.read_token()? {
            self.board
                .update(|b| b.rejected_expiry = Some(token.expires_at))?;
        }
        self.lapse(reason).await
    }

    /// A usable token: clear a lapse, and send the "expires soon" notice once.
    async fn valid(self: &Arc<Self>, expires_at: DateTime<Utc>) -> Result<Freshness, SignInError> {
        let now = self.clock.now();
        let soon = EXPIRES_SOON_HOURS;
        let hours = i64::from(self.session_hours);
        let ends_by = self.board.update(|b| {
            if b.lapsed || b.signed_in_at.is_none() {
                b.lapsed = false;
                b.lapse_reason = None;
                b.signed_in_at = Some(now);
                b.soon_notified_for = None;
            }
            let start = b.signed_in_at?;
            let ends = start + Duration::hours(hours);
            let due = now >= ends - Duration::hours(i64::from(soon));
            (due && b.soon_notified_for != Some(start)).then(|| {
                b.soon_notified_for = Some(start);
                ends
            })
        })?;
        if let Some(ends_by) = ends_by {
            let notice = Notice::ExpiresSoon {
                session: self.session.name.clone(),
                ends_by,
            };
            if let Err(e) = self.channel.send(&notice).await {
                tracing::warn!(error = %e, "AWS sign-in: the expires-soon notice was not delivered");
                self.board.update(|b| b.soon_notified_for = None)?;
            }
        }
        Ok(Freshness::Fresh { expires_at })
    }

    /// Record a lapse and act on it once; see the module doc.
    pub(crate) async fn lapse(self: &Arc<Self>, reason: &str) -> Result<Freshness, SignInError> {
        let now = self.clock.now();
        let mode = self.self_start;
        let action = self.board.update(|b| {
            b.record_lapse(reason);
            decide(b, mode, now, std::process::id())
        })?;
        match action {
            LapseAction::Nothing => {}
            LapseAction::Notify(lapse) => {
                let notice = Notice::SignInNeeded {
                    session: self.session.name.clone(),
                    reason: reason.to_owned(),
                };
                if let Err(e) = self.channel.send(&notice).await {
                    tracing::warn!(error = %e, "AWS sign-in: the sign-in-needed notice was not delivered");
                    self.board.update(|b| {
                        if b.notified_lapse == lapse {
                            b.notified_lapse = lapse - 1;
                        }
                    })?;
                }
            }
            LapseAction::StartFlow(lapse) => {
                let keeper = Arc::clone(self);
                // #14805: the flight starts before the spawn, so the daemon's
                // next idle check already sees it, and ends when the flow does.
                let flight = self.flights.begin();
                let handle = tokio::spawn(async move {
                    let _flight = flight;
                    keeper.run_flow(lapse).await
                });
                if let Ok(mut slot) = self.last_flow.lock() {
                    *slot = Some(handle);
                }
            }
        }
        tracing::warn!("{}: {reason}", super::SIGN_IN_NEEDED);
        Ok(Freshness::SignInNeeded {
            reason: reason.to_owned(),
        })
    }

    /// The cached token, once no link sits on its path.
    ///
    /// Why: #14805 — a link at `.aws`, `sso`, `cache` or the file would
    /// point the isolated cache at another one, such as the owner's.
    /// Test: `super::tests::isolation_tests::a_linked_cache_path_is_refused_and_no_token_is_written`.
    pub(crate) fn read_token(&self) -> Result<Option<CachedToken>, SignInError> {
        isolation::refuse_cache_links(&self.cache_file)?;
        token_cache::read(&self.cache_file)
    }

    /// Write `token`, once no link sits on its path; see [`Self::read_token`].
    pub(crate) fn write_token(&self, token: &CachedToken) -> Result<(), SignInError> {
        isolation::refuse_cache_links(&self.cache_file)?;
        token_cache::write(&self.cache_file, token)
    }

    /// The flow this process started last, if any, taken.
    pub fn take_flow(&self) -> Option<JoinHandle<Result<FlowOutcome, SignInError>>> {
        self.last_flow.lock().ok().and_then(|mut slot| slot.take())
    }
}

/// The action for a lapse under `mode` at `now`, recorded on `board`.
///
/// What: `off` does nothing. `notify` sends one notice per lapse.
/// `start-device-code` claims the one flow when none is live and the lapse's
/// flow was not declined (its notice is the device code); after a declined
/// flow, one notice at most.
/// Test: `super::tests::keeper_tests::each_mode_decides_once_per_lapse`.
pub(crate) fn decide(
    board: &mut Board,
    mode: SelfStart,
    now: DateTime<Utc>,
    pid: u32,
) -> LapseAction {
    let notify_once = |board: &mut Board| {
        if board.notified_lapse < board.lapse {
            board.notified_lapse = board.lapse;
            LapseAction::Notify(board.lapse)
        } else {
            LapseAction::Nothing
        }
    };
    match mode {
        SelfStart::Off => LapseAction::Nothing,
        SelfStart::Notify => notify_once(board),
        SelfStart::StartDeviceCode if board.flow_live(now) => LapseAction::Nothing,
        SelfStart::StartDeviceCode if board.declined_lapse < board.lapse => {
            board.flow = Some(PendingFlow {
                pid,
                lapse: board.lapse,
                user_code: None,
                verification_uri: None,
                expires_at: now + Duration::seconds(CLAIM_SECS),
            });
            board.notified_lapse = board.lapse;
            LapseAction::StartFlow(board.lapse)
        }
        SelfStart::StartDeviceCode => notify_once(board),
    }
}
