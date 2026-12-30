//! The scope policy: mode, allowlists and the tm socket (#14699).
//!
//! Why: the mode must come from daemon config, never from the environment,
//! and a sandbox daemon must read its own config under its `--dir`.
//! What: [`ScopePolicy::load`] reads `<data dir>/scope.toml`. Absent, the
//! policy is report mode with the default tm executables and no external
//! clients. Present but unreadable or malformed, it is enforce mode, so a bad
//! file can only narrow access. [`ScopePolicy::hash`] names the policy in the
//! start log so a change is visible.
//! Test: `policy_defaults_to_report_and_parses_enforce`,
//! `policy_malformed_file_is_enforce`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The config file, directly under the daemon's data directory.
pub const SCOPE_CONFIG_FILE: &str = "scope.toml";

/// The audit file, under `<data dir>/logs/`.
pub const SCOPE_AUDIT_FILE: &str = "scope-audit.jsonl";

/// The default bound on one tm exchange.
const DEFAULT_TM_TIMEOUT: Duration = Duration::from_millis(500);

/// Classify, audit and allow; or classify, audit and refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeMode {
    /// Every call is allowed; a call enforce would refuse is audited
    /// `would_deny`. The default.
    Report,
    /// A call outside the caller's scope is refused and audited `deny`.
    Enforce,
}

impl ScopeMode {
    /// The audit spelling: `report` or `enforce`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Report => "report",
            Self::Enforce => "enforce",
        }
    }
}

/// `scope.toml` as written.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeFile {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    external_exes: Vec<PathBuf>,
    #[serde(default)]
    tm_exes: Option<Vec<PathBuf>>,
    #[serde(default)]
    tm_socket: Option<PathBuf>,
    #[serde(default)]
    tm_timeout_ms: Option<u64>,
}

/// The policy one daemon runs under.
///
/// What: `external_exes` are executables whose process, with no tm root
/// above it, is External (owner ruling D73: full access, audited).
/// `tm_exes` are the executables the tm daemon may run as; a server on the
/// tm socket running anything else is refused. Paths compare canonicalized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopePolicy {
    /// Report or enforce.
    pub mode: ScopeMode,
    /// Executables classified External when no tm root is above them.
    pub external_exes: Vec<PathBuf>,
    /// Executables the tm daemon may run as.
    pub tm_exes: Vec<PathBuf>,
    /// tm's socket.
    pub tm_socket: PathBuf,
    /// The bound on one tm exchange.
    pub tm_timeout: Duration,
}

impl ScopePolicy {
    /// Report mode, no external clients, the given tm socket and executables.
    pub fn report(tm_socket: PathBuf, tm_exes: Vec<PathBuf>) -> Self {
        Self {
            mode: ScopeMode::Report,
            external_exes: Vec::new(),
            tm_exes,
            tm_socket,
            tm_timeout: DEFAULT_TM_TIMEOUT,
        }
    }

    /// Read `<data_dir>/scope.toml`.
    ///
    /// Why: see the module docs.
    /// What: `mode = "report"` or `mode = "enforce"`; `external_exes`,
    /// `tm_exes`, `tm_socket` and `tm_timeout_ms` are optional. The tm socket
    /// defaults to `<data_dir>/../trusty-mpm/trusty-mpm.sock`, the path the tm
    /// daemon binds under the same data root, and the executables to `tm` and
    /// `trusty-mpm` in `~/.cargo/bin`. Returns the policy and, when the file
    /// was unusable, why.
    /// Test: `policy_defaults_to_report_and_parses_enforce`,
    /// `policy_malformed_file_is_enforce`.
    pub fn load(data_dir: &Path) -> (Self, Option<String>) {
        let defaults = Self::report(default_tm_socket(data_dir), default_tm_exes());
        let path = data_dir.join(SCOPE_CONFIG_FILE);
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (defaults, None),
            Err(e) => return enforce(defaults, format!("read {}: {e}", path.display())),
        };
        let file: ScopeFile = match toml::from_str(&raw) {
            Ok(file) => file,
            Err(e) => return enforce(defaults, format!("parse {}: {e}", path.display())),
        };
        let mode = match file.mode.as_deref() {
            None | Some("report") => ScopeMode::Report,
            Some("enforce") => ScopeMode::Enforce,
            Some(other) => return enforce(defaults, format!("unknown mode {other:?}")),
        };
        let policy = Self {
            mode,
            external_exes: file.external_exes,
            tm_exes: file.tm_exes.unwrap_or(defaults.tm_exes),
            tm_socket: file.tm_socket.unwrap_or(defaults.tm_socket),
            tm_timeout: file
                .tm_timeout_ms
                .map_or(DEFAULT_TM_TIMEOUT, Duration::from_millis),
        };
        (policy, None)
    }

    /// A short digest of the whole policy, for the start log.
    pub fn hash(&self) -> String {
        let text = format!("{self:?}");
        let digest = Sha256::digest(text.as_bytes());
        hex::encode(&digest[..8])
    }
}

/// `defaults` switched to enforce, with the reason the file was unusable.
fn enforce(mut defaults: ScopePolicy, why: String) -> (ScopePolicy, Option<String>) {
    defaults.mode = ScopeMode::Enforce;
    (defaults, Some(why))
}

/// tm's socket beside this daemon's data directory.
///
/// What: the data directory is `<root>/trusty-memory`; tm binds
/// `<root>/trusty-mpm/trusty-mpm.sock` (`daemon_socket_path`). The
/// `TRUSTY_MPM_SOCKET` override is not read: the environment never decides
/// scope.
fn default_tm_socket(data_dir: &Path) -> PathBuf {
    data_dir
        .parent()
        .unwrap_or(data_dir)
        .join("trusty-mpm")
        .join("trusty-mpm.sock")
}

/// `tm` and `trusty-mpm` in `~/.cargo/bin`.
fn default_tm_exes() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let bin = home.join(".cargo").join("bin");
    vec![bin.join("tm"), bin.join("trusty-mpm")]
}
