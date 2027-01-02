//! The one shared record of the assistants' sign-in (Db3).
//!
//! Why: both assistants can see the same lapse at once, from one Runner or
//! from two daemon processes. The owner must get one notice per lapse and at
//! most one pending device code, so the decision is made once, under a file
//! lock every process takes.
//! What: [`Board`] is `<state dir>/board.json` (0600, in a 0700 directory):
//! the lapse counter, whether the sign-in is lapsed, the lapse a notice was
//! sent for, the lapse a flow was declined in, the pending flow, the last
//! flow outcome, and when the current sign-in started. [`BoardStore::update`]
//! reads, changes and rewrites it (temp file + rename) under an exclusive
//! lock on `board.lock`, held only for that read and write.
//! [`BoardStore::refresh_lock`] is a second lock, `refresh.lock`, held across
//! one token refresh so that only one process refreshes.
//! Test: `super::tests::keeper_tests`.

use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::SignInError;
use super::channel::FlowOutcome;
use super::isolation::owner_only;

/// The pending device-code flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingFlow {
    /// The process running the poll.
    pub pid: u32,
    /// The lapse it was started for.
    pub lapse: u64,
    /// The code the owner approves; `None` until AWS answered the start.
    pub user_code: Option<String>,
    /// The page the owner opens; `None` until AWS answered the start.
    pub verification_uri: Option<String>,
    /// When the claim, then the device code, expires.
    pub expires_at: DateTime<Utc>,
}

/// The shared sign-in record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Board {
    /// Lapses seen; advances only when a valid sign-in lapses.
    pub lapse: u64,
    /// Whether the sign-in is lapsed now.
    pub lapsed: bool,
    /// Why it lapsed.
    pub lapse_reason: Option<String>,
    /// The last lapse a sign-in-needed notice was sent for.
    pub notified_lapse: u64,
    /// The last lapse whose flow was refused or expired; no assistant starts
    /// another flow in it (the owner can, with `ta aws-sign-in start`).
    pub declined_lapse: u64,
    /// The pending flow, if any.
    pub flow: Option<PendingFlow>,
    /// How the last flow ended.
    pub last_outcome: Option<FlowOutcome>,
    /// When the current sign-in started, as ta saw it.
    pub signed_in_at: Option<DateTime<Utc>>,
    /// The sign-in an "expires soon" notice was sent for.
    pub soon_notified_for: Option<DateTime<Utc>>,
    /// The expiry of a cached token AWS refused on a call; that token is not
    /// used again.
    pub rejected_expiry: Option<DateTime<Utc>>,
}

impl Board {
    /// Whether a flow is pending at `now`: claimed, not expired, and its
    /// process alive.
    pub fn flow_live(&self, now: DateTime<Utc>) -> bool {
        self.flow
            .as_ref()
            .is_some_and(|f| f.expires_at > now && process_alive(f.pid))
    }

    /// Record a lapse: the counter advances only from a valid state.
    pub fn record_lapse(&mut self, reason: &str) {
        if !self.lapsed {
            self.lapsed = true;
            self.lapse += 1;
        }
        self.lapse_reason = Some(reason.to_owned());
    }
}

/// The board file and its locks in one state directory.
#[derive(Debug, Clone)]
pub struct BoardStore {
    dir: PathBuf,
}

/// Holds `refresh.lock`; dropping it releases the lock.
pub struct RefreshGuard {
    _file: std::fs::File,
}

impl BoardStore {
    /// The store in `dir`.
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `<home>/.trusty-agents/aws-signin`.
    pub fn dir_for_home(home: &Path) -> PathBuf {
        crate::assistants::app_dir(home).join("aws-signin")
    }

    /// The state directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn board_path(&self) -> PathBuf {
        self.dir.join("board.json")
    }

    fn ensure_dir(&self) -> Result<(), SignInError> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .map_err(SignInError::io(&self.dir))?;
        owner_only(&self.dir, 0o077)
    }

    fn open_lock(&self, name: &str) -> Result<std::fs::File, SignInError> {
        self.ensure_dir()?;
        let path = self.dir.join(name);
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(SignInError::io(path))
    }

    /// The board now; a missing file is the default board.
    pub fn read(&self) -> Result<Board, SignInError> {
        let path = self.board_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Board::default()),
            Err(source) => return Err(SignInError::io(path)(source)),
        };
        serde_json::from_str(&text).map_err(|e| SignInError::Cache {
            path,
            reason: format!("the sign-in board is not valid: {:?}", e.classify()),
        })
    }

    /// Change the board under the lock; `f`'s answer is returned only when
    /// the change was written.
    ///
    /// What: a board that does not read, or a write that fails, is an error
    /// and nothing the caller decided in `f` stands.
    /// Test: `super::tests::keeper_tests::an_unwritable_board_sends_no_notice`.
    pub fn update<T>(&self, f: impl FnOnce(&mut Board) -> T) -> Result<T, SignInError> {
        let lock = self.open_lock("board.lock")?;
        fs4::FileExt::lock(&lock).map_err(SignInError::io(self.dir.join("board.lock")))?;
        let result = self.update_locked(f);
        let _ = fs4::FileExt::unlock(&lock);
        result
    }

    fn update_locked<T>(&self, f: impl FnOnce(&mut Board) -> T) -> Result<T, SignInError> {
        let before = self.read()?;
        let mut board = before.clone();
        let out = f(&mut board);
        if board != before {
            self.write(&board)?;
        }
        Ok(out)
    }

    fn write(&self, board: &Board) -> Result<(), SignInError> {
        let path = self.board_path();
        let body = serde_json::to_vec_pretty(board).map_err(|e| SignInError::Cache {
            path: path.clone(),
            reason: format!("the board did not serialise: {:?}", e.classify()),
        })?;
        let temp = self.dir.join(format!(".board-{}.tmp", std::process::id()));
        let written = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temp)?;
            file.write_all(&body)?;
            file.sync_all()?;
            std::fs::rename(&temp, &path)
        })();
        written.map_err(|source| {
            let _ = std::fs::remove_file(&temp);
            SignInError::Io { path, source }
        })
    }

    /// Take `refresh.lock`, waiting for another holder on a blocking thread.
    pub async fn refresh_lock(&self) -> Result<RefreshGuard, SignInError> {
        let file = self.open_lock("refresh.lock")?;
        let path = self.dir.join("refresh.lock");
        tokio::task::spawn_blocking(move || {
            fs4::FileExt::lock(&file)
                .map(|()| RefreshGuard { _file: file })
                .map_err(SignInError::io(path))
        })
        .await
        .map_err(|e| SignInError::Io {
            path: self.dir.join("refresh.lock"),
            source: std::io::Error::other(e.to_string()),
        })?
    }
}

/// Whether `pid` names a live process.
fn process_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: kill(2) with signal 0 sends nothing; it only checks the pid.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}
