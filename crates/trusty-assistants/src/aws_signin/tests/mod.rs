//! Tests for the AWS sign-in (Db3).
//!
//! Why: every sign-in path is proven with no AWS access and no model: a fake
//! SSO-OIDC ([`FakeOidc`]), a recording owner channel ([`Recording`]), a set
//! clock ([`TestClock`]) whose sleeper advances it, and temp directories for
//! the isolated home, the token cache and the board.
//! What: the shared fixtures; the tests live in the submodules.
//! Test: this module IS the test surface.

mod cache_tests;
mod gate_tests;
mod isolation_tests;
mod keeper_tests;
mod key_tests;
mod oidc_tests;
mod sdk_chain_tests;
mod settings_tests;

use std::collections::VecDeque;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone as _, Utc};

use super::SignInError;
use super::aws_files::SsoSession;
use super::board::BoardStore;
use super::channel::{Notice, OwnerChannel};
use super::keeper::{Clock, SignInKeeper, Sleeper};
use super::oidc::{DeviceStart, OidcError, Registration, SsoOidc, TokenGrant};
use super::settings::SelfStart;
use super::token_cache::{self, CachedToken};

/// A fixed start time for every test clock.
pub(crate) fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 1, 1, 12, 0, 0)
        .single()
        .expect("a valid time")
}

/// A clock tests move by hand.
pub(crate) struct TestClock(Mutex<DateTime<Utc>>);

impl TestClock {
    pub(crate) fn at(now: DateTime<Utc>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(now)))
    }

    pub(crate) fn advance(&self, secs: i64) {
        let mut now = self.0.lock().expect("clock lock");
        *now += Duration::seconds(secs);
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().expect("clock lock")
    }
}

/// A sleeper that advances the test clock instead of waiting.
pub(crate) struct ClockSleeper(pub(crate) Arc<TestClock>);

#[async_trait]
impl Sleeper for ClockSleeper {
    async fn sleep(&self, secs: u64) {
        self.0.advance(i64::try_from(secs).unwrap_or(i64::MAX));
        tokio::task::yield_now().await;
    }
}

/// A scripted SSO-OIDC that counts its calls.
pub(crate) struct FakeOidc {
    pub(crate) registers: AtomicU32,
    pub(crate) starts: AtomicU32,
    pub(crate) polls: AtomicU32,
    pub(crate) refreshes: AtomicU32,
    pub(crate) refresh_answer: Mutex<Result<TokenGrant, OidcError>>,
    pub(crate) refresh_delay_ms: u64,
    pub(crate) start_answer: Mutex<Result<DeviceStart, OidcError>>,
    /// Poll answers in order; when empty, `AuthorizationPending`.
    pub(crate) poll_script: Mutex<VecDeque<Result<TokenGrant, OidcError>>>,
}

pub(crate) fn grant(token: &str, refresh: Option<&str>) -> TokenGrant {
    TokenGrant {
        access_token: token.to_owned(),
        expires_in: 3600,
        refresh_token: refresh.map(str::to_owned),
    }
}

pub(crate) fn device_start(expires_in: i64) -> DeviceStart {
    DeviceStart {
        device_code: "device-code-not-shown".into(),
        user_code: "ABCD-EFGH".into(),
        verification_uri: "https://portal.example.invalid/device".into(),
        verification_uri_complete: Some(
            "https://portal.example.invalid/device?user_code=ABCD-EFGH".into(),
        ),
        expires_in,
        interval: 5,
    }
}

impl FakeOidc {
    pub(crate) fn plain() -> Self {
        Self {
            registers: AtomicU32::new(0),
            starts: AtomicU32::new(0),
            polls: AtomicU32::new(0),
            refreshes: AtomicU32::new(0),
            refresh_answer: Mutex::new(Ok(grant("refreshed-access", Some("rotated-refresh")))),
            refresh_delay_ms: 0,
            start_answer: Mutex::new(Ok(device_start(600))),
            poll_script: Mutex::new(VecDeque::new()),
        }
    }

    pub(crate) fn script_polls(&self, answers: Vec<Result<TokenGrant, OidcError>>) {
        *self.poll_script.lock().expect("lock") = answers.into();
    }

    pub(crate) fn count(counter: &AtomicU32) -> u32 {
        counter.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl SsoOidc for FakeOidc {
    async fn register_client(
        &self,
        _region: &str,
        _scopes: &[String],
    ) -> Result<Registration, OidcError> {
        self.registers.fetch_add(1, Ordering::SeqCst);
        Ok(Registration {
            client_id: "client-id".into(),
            client_secret: "client-secret-not-shown".into(),
            expires_at: t0() + Duration::days(90),
        })
    }

    async fn start_device_authorization(
        &self,
        _region: &str,
        _registration: &Registration,
        _start_url: &str,
    ) -> Result<DeviceStart, OidcError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.start_answer.lock().expect("lock").clone()
    }

    async fn create_token_device(
        &self,
        _region: &str,
        _registration: &Registration,
        _device_code: &str,
    ) -> Result<TokenGrant, OidcError> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        self.poll_script
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or(Err(OidcError::AuthorizationPending))
    }

    async fn refresh(
        &self,
        _region: &str,
        _registration: &Registration,
        _refresh_token: &str,
    ) -> Result<TokenGrant, OidcError> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        if self.refresh_delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(self.refresh_delay_ms)).await;
        }
        self.refresh_answer.lock().expect("lock").clone()
    }
}

/// An owner channel that records every notice, or refuses all of them.
#[derive(Default)]
pub(crate) struct Recording {
    pub(crate) sent: Mutex<Vec<Notice>>,
    pub(crate) refuse: bool,
}

impl Recording {
    pub(crate) fn kinds(&self) -> Vec<&'static str> {
        self.sent
            .lock()
            .expect("lock")
            .iter()
            .map(Notice::kind)
            .collect()
    }
}

#[async_trait]
impl OwnerChannel for Recording {
    async fn send(&self, notice: &Notice) -> Result<(), SignInError> {
        if self.refuse {
            return Err(SignInError::Channel("refused by the test".into()));
        }
        self.sent.lock().expect("lock").push(notice.clone());
        Ok(())
    }
}

/// `dir`, created 0700.
pub(crate) fn private_dir(dir: &Path) -> PathBuf {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .expect("create a private dir");
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    dir.to_path_buf()
}

/// The test session.
pub(crate) fn session() -> SsoSession {
    SsoSession {
        name: "assistants".into(),
        start_url: "https://portal.example.invalid/start".into(),
        region: "us-east-1".into(),
        scopes: vec!["sso:account:access".into()],
    }
}

/// A cached token expiring at `expires_at`; refreshable when `refreshable`.
pub(crate) fn token(expires_at: DateTime<Utc>, refreshable: bool) -> CachedToken {
    CachedToken {
        access_token: "cached-access-not-shown".into(),
        expires_at,
        refresh_token: refreshable.then(|| "cached-refresh-not-shown".to_owned()),
        client_id: Some("client-id".into()),
        client_secret: Some("client-secret-not-shown".into()),
        registration_expires_at: Some(t0() + Duration::days(90)),
        region: Some("us-east-1".into()),
        start_url: Some("https://portal.example.invalid/start".into()),
    }
}

/// One isolated home with a keeper on fakes.
pub(crate) struct Fixture {
    pub(crate) _root: tempfile::TempDir,
    pub(crate) cache_file: PathBuf,
    pub(crate) board_dir: PathBuf,
    pub(crate) oidc: Arc<FakeOidc>,
    pub(crate) channel: Arc<Recording>,
    pub(crate) clock: Arc<TestClock>,
    pub(crate) mode: SelfStart,
}

impl Fixture {
    pub(crate) fn new(mode: SelfStart) -> Self {
        Self::with_oidc(mode, FakeOidc::plain())
    }

    pub(crate) fn with_oidc(mode: SelfStart, oidc: FakeOidc) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let home = private_dir(&root.path().join("home"));
        let cache_dir = private_dir(&super::isolation::cache_dir_in(&home));
        let cache_file = super::isolation::cache_file_in(&cache_dir, &session().name);
        let board_dir = BoardStore::dir_for_home(&home);
        Self {
            _root: root,
            cache_file,
            board_dir,
            oidc: Arc::new(oidc),
            channel: Arc::new(Recording::default()),
            clock: TestClock::at(t0()),
            mode,
        }
    }

    /// A keeper on this fixture: one assistant. Call twice for two.
    pub(crate) fn keeper(&self) -> Arc<SignInKeeper> {
        self.keeper_with(Arc::clone(&self.channel) as Arc<dyn OwnerChannel>)
    }

    pub(crate) fn keeper_with(&self, channel: Arc<dyn OwnerChannel>) -> Arc<SignInKeeper> {
        Arc::new(SignInKeeper {
            session: session(),
            cache_file: self.cache_file.clone(),
            self_start: self.mode,
            session_hours: super::settings::DEFAULT_SESSION_HOURS,
            board: BoardStore::in_dir(&self.board_dir),
            oidc: Arc::clone(&self.oidc) as Arc<dyn SsoOidc>,
            channel,
            clock: Arc::clone(&self.clock) as Arc<dyn Clock>,
            sleeper: Arc::new(ClockSleeper(Arc::clone(&self.clock))),
            flights: super::flights::Flights::new(),
            last_flow: Mutex::new(None),
        })
    }

    pub(crate) fn seed(&self, token: &CachedToken) {
        token_cache::write(&self.cache_file, token).expect("seed the token cache");
    }

    pub(crate) fn cached(&self) -> Option<CachedToken> {
        token_cache::read(&self.cache_file).expect("read the token cache")
    }

    pub(crate) fn board(&self) -> super::board::Board {
        BoardStore::in_dir(&self.board_dir)
            .read()
            .expect("read the board")
    }
}

/// The file mode of `path`, permission bits only.
pub(crate) fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o7777
}
