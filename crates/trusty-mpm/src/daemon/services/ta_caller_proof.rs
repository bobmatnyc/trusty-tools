//! Whether a daemon-socket caller IS the registered `ta ask-daemon` binary
//! (#13316 S0).
//!
//! Why: per #13316, the daemon's result-send and
//! read-back routes each need "a process-level caller proof for the `ta`
//! process". A same-user process can connect to the 0600 socket, read any
//! token file and run any binary, but it cannot change the pid the kernel
//! reports for the socket peer, nor make another executable carry `ta`'s
//! code signature or file hash. HTTP carries no kernel peer, so it never
//! proves a caller (as `ask_owner`'s HTTP twin, #9856).
//! What: [`prove`] turns a [`TaPeer`] into a [`TaCaller`]. The #8531 kernel
//! peer pid ([`RepairPeer`]) must still name the process seen at accept
//! ([`peer_start_time`]); its executable ([`OsProcessTable::executable`]:
//! `proc_pidpath` on macOS, `/proc/<pid>/exe` on Linux), canonicalised, must
//! EXACTLY equal a binary in the pin registry `channels/ta-caller.toml`. No
//! ancestor walk: a shell or interpreter `ta` spawns is another executable
//! and is refused. The kernel-read argv must be `<that exe> ask-daemon <id>`
//! ([`ta_argv_ok`]); that pins the role only, not the attacker (see
//! `ta_caller_argv`). The pinned identity is then checked: the macOS
//! code-signature requirement (signing identifier AND Team ID — the Team ID
//! alone admits every trusty-signed binary, `tm` included) when the entry
//! names one and the host checks signatures, else the sha256 of the running
//! executable; then the pid's start time is read again (see
//! `ta_caller_codesign` for the pid race this bounds). The registry names
//! `ta` only; `tagent` gets no entry. [`recheck`] repeats every check,
//! argv included, after a request body is read (TOCTOU). Every miss is
//! [`TaCaller::Unproven`] with a distinct [`UnprovenReason`] and exactly one
//! audit line. `mpm.channels.result.send` (`daemon::rpc::ta_result`) is the
//! route that calls it; every function here blocks, so a caller runs it on
//! the blocking pool.
//!
//! Guarantee: `Proven` means the pinned `ta ask-daemon` held the connecting
//! pid at check and at recheck time. It does NOT prove `ta` wrote the
//! request bytes: a same-user process can connect, fork a child that keeps
//! the fd, then exec the real `ta ask-daemon x` in the connecting pid; code
//! injected through `DYLD_INSERT_LIBRARIES`/`LD_PRELOAD`, or ptrace of an
//! unsigned dev binary, is the same class. This gap is accepted (#13316):
//! no nonce or second check binds the channel, so the proof names which
//! program opened the connection, never who wrote the message. The route it
//! guards bounds the cost: a fixed destination and neutralised text.
//! Test: `ta_caller_proof_tests.rs`.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use trusty_common::uds::server::RequestPeer;
use trusty_secrets::ancestry::{OsProcessTable, ProcessTable as _};

use super::delegation_repair_caller::RepairPeer;
use super::ta_caller_argv::ta_argv_ok;
use super::ta_caller_codesign::{
    CODESIGN, CODESIGN_TIMEOUT, CodesignRun, codesign_verdict, run_bounded,
};
use crate::core::twin_arming::{PeerPidError, ProcessFacts, peer_start_time, process_facts};

/// The file name every registered binary must carry: `ta`, never `tagent`.
const TA_FILE_NAME: &str = "ta";

/// The pin registry's file name, under the daemon's `channels/` directory.
pub const REGISTRY_FILE: &str = "ta-caller.toml";

/// The largest registry the daemon reads; a larger file is refused.
const REGISTRY_MAX_BYTES: u64 = 64 * 1024;

/// The transport a request arrived on (#13316).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaPeer {
    /// HTTP: no kernel-reported peer, never proven.
    Http,
    /// The daemon socket, with the #8531 kernel peer.
    Socket(RepairPeer),
}

impl TaPeer {
    /// The peer of a socket request, from the socket server's kernel read.
    pub fn from_socket(peer: Option<RequestPeer>) -> Self {
        Self::Socket(RepairPeer::from_socket(peer))
    }
}

/// Why a caller is not the proven `ta` (#13316). Each miss has its own code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnprovenReason {
    /// The request came over HTTP.
    Http,
    /// The socket could not read the peer pid from the kernel.
    NoPeerPid,
    /// The process table has no readable entry for the peer pid.
    ProcessUnreadable,
    /// The peer pid now names a process started after the request arrived.
    ReusedPid,
    /// The peer's executable path could not be read or canonicalised.
    ExeUnreadable,
    /// The pin registry does not exist, or its location is unresolved.
    RegistryMissing,
    /// The pin registry is unreadable, unparsable or fails validation.
    RegistryInvalid,
    /// The peer's executable is not a registered `ta` binary.
    PathMismatch,
    /// The running executable's sha256 differs from the pin.
    HashMismatch,
    /// The running code does not satisfy the pinned signature requirement
    /// (`codesign` exit 1 or 3).
    SignatureMismatch,
    /// `codesign` did not finish within [`CODESIGN_TIMEOUT`].
    CodesignTimeout,
    /// `codesign` could not be started or waited on.
    CodesignUnavailable,
    /// `codesign` exited with any other non-zero status, or a signal.
    CodesignFailed,
    /// The pinned identity could not be checked on this host.
    IdentityUnavailable,
    /// The peer's argv could not be read from the kernel.
    ArgvUnreadable,
    /// The peer's argv is not `<pinned exe> ask-daemon <id>`.
    ArgvMismatch,
    /// The post-read recheck no longer matches the proven caller.
    RecheckMismatch,
}

impl UnprovenReason {
    /// The audit code.
    pub fn code(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::NoPeerPid => "no_peer_pid",
            Self::ProcessUnreadable => "process_unreadable",
            Self::ReusedPid => "reused_pid",
            Self::ExeUnreadable => "exe_unreadable",
            Self::RegistryMissing => "registry_missing",
            Self::RegistryInvalid => "registry_invalid",
            Self::PathMismatch => "path_mismatch",
            Self::HashMismatch => "hash_mismatch",
            Self::SignatureMismatch => "signature_mismatch",
            Self::CodesignTimeout => "codesign_timeout",
            Self::CodesignUnavailable => "codesign_unavailable",
            Self::CodesignFailed => "codesign_failed",
            Self::IdentityUnavailable => "identity_unavailable",
            Self::ArgvUnreadable => "argv_unreadable",
            Self::ArgvMismatch => "argv_mismatch",
            Self::RecheckMismatch => "recheck_mismatch",
        }
    }
}

/// One refusal: the reason, the peer pid when one was known, and the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Which check failed.
    pub reason: UnprovenReason,
    /// The kernel peer pid, when the transport gave one.
    pub pid: Option<u32>,
    /// What failed, for the audit line and the route's error message.
    pub detail: String,
}

impl Refusal {
    fn new(reason: UnprovenReason, pid: Option<u32>, detail: impl Into<String>) -> Self {
        Self {
            reason,
            pid,
            detail: detail.into(),
        }
    }
}

/// The identity a registered `ta` binary is pinned to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaIdentity {
    /// A macOS code signature: Apple-anchored, this team, this identifier.
    Signed {
        /// The Developer ID Team ID (`[A-Z0-9]{10}`).
        team_id: String,
        /// The code-signing identifier.
        identifier: String,
    },
    /// The lowercase hex sha256 of the executable file.
    Sha256(String),
}

impl TaIdentity {
    /// The macOS code requirement a `Signed` pin checks.
    // #13316: the form trusty-daemon-common's `SignSpec::requirement` signs to.
    fn requirement(team_id: &str, identifier: &str) -> String {
        format!(
            "identifier \"{identifier}\" and anchor apple generic and \
             certificate leaf[subject.OU] = \"{team_id}\""
        )
    }
}

/// A caller proven to be the registered `ta`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenTa {
    /// The kernel peer pid.
    pub pid: u32,
    /// The canonical executable path, equal to a registry entry.
    pub exe: PathBuf,
    /// The identity that was verified.
    pub identity: TaIdentity,
    /// The peer's start time, Unix seconds; [`recheck`] requires it unchanged.
    pub start_time: u64,
}

/// The outcome of a caller proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaCaller {
    /// The peer is the registered `ta`.
    Proven(ProvenTa),
    /// The peer is not proven; nothing may be sent for it.
    Unproven(Refusal),
}

/// The pin registry, `channels/ta-caller.toml`; a closed schema.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaCallerRegistry {
    /// One `[[binary]]` table per registered `ta` executable.
    #[serde(rename = "binary")]
    pub binaries: Vec<TaBinary>,
}

/// One registered `ta` executable and its pin.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaBinary {
    /// The absolute executable path.
    pub path: PathBuf,
    /// The lowercase hex sha256 pin (dev builds, Linux).
    pub sha256: Option<String>,
    /// The Developer ID Team ID of a signed release build.
    pub team_id: Option<String>,
    /// The code-signing identifier of a signed release build.
    pub identifier: Option<String>,
}

impl TaBinary {
    /// The pin this host checks: the signature when the entry names one and
    /// `signs`, else the sha256; `Err` when neither applies.
    fn pin(&self, signs: bool) -> Result<TaIdentity, String> {
        if let (true, Some(team_id), Some(identifier)) = (signs, &self.team_id, &self.identifier) {
            return Ok(TaIdentity::Signed {
                team_id: team_id.clone(),
                identifier: identifier.clone(),
            });
        }
        self.sha256
            .as_ref()
            .map(|h| TaIdentity::Sha256(h.to_ascii_lowercase()))
            .ok_or_else(|| {
                format!(
                    "the entry for {} names only a code signature, which this host cannot \
                     check; add a sha256 pin",
                    self.path.display()
                )
            })
    }

    /// `Err` naming the first rule the entry breaks.
    fn validate(&self) -> Result<(), String> {
        let at = self.path.display();
        if !self.path.is_absolute() {
            return Err(format!("binary path {at} is not absolute"));
        }
        // #13316 D2: the registry names `ta` only; `tagent` gets no entry.
        if self.path.file_name().is_none_or(|n| n != TA_FILE_NAME) {
            return Err(format!(
                "{at}: only a binary named `{TA_FILE_NAME}` may be registered"
            ));
        }
        // #13316 D2: a Team ID alone admits every trusty-signed binary.
        if self.team_id.is_some() && self.identifier.is_none() {
            return Err(format!("{at}: team_id needs an identifier"));
        }
        if self.identifier.is_some() && self.team_id.is_none() {
            return Err(format!("{at}: identifier needs a team_id"));
        }
        if self.team_id.is_none() && self.sha256.is_none() {
            return Err(format!("{at}: names neither a signature nor a sha256 pin"));
        }
        // #13316: both reach a code-requirement string; no quote may escape it.
        let team_ok = |t: &String| {
            t.len() == 10
                && t.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        };
        if !self.team_id.as_ref().is_none_or(team_ok) {
            return Err(format!("{at}: team_id must be 10 of A-Z, 0-9"));
        }
        let id_ok = |i: &String| {
            !i.is_empty()
                && i.len() <= 128
                && i.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if !self.identifier.as_ref().is_none_or(id_ok) {
            return Err(format!(
                "{at}: identifier must be 1-128 of A-Z, a-z, 0-9, . _ -"
            ));
        }
        let hash_ok = |h: &String| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit());
        if !self.sha256.as_ref().is_none_or(hash_ok) {
            return Err(format!("{at}: sha256 must be 64 hex digits"));
        }
        Ok(())
    }
}

/// The pin registry path under `home`:
/// `~/.trusty-tools/trusty-mpm/channels/ta-caller.toml`.
///
/// What: `Err` when the config dir is unresolved — fail closed, never `$HOME`.
pub fn registry_path(home: &Path) -> Result<PathBuf, String> {
    let base = crate::core::config_base::try_config_base_under(home)
        .map_err(|e| format!("the config dir is unresolved: {e}"))?;
    Ok(trusty_common::crate_config::crate_config_dir_at(
        &base,
        crate::core::trusty_tools_config::CRATE_NAME,
    )
    .join("channels")
    .join(REGISTRY_FILE))
}

/// Parse and validate registry text.
///
/// What: TOML into the closed [`TaCallerRegistry`] schema — an unknown key
/// is an error — then every entry validated; an empty list is an error.
/// Test: `an_unknown_registry_key_is_refused_caller_unproven`.
pub fn parse_registry(text: &str) -> Result<TaCallerRegistry, String> {
    let registry: TaCallerRegistry =
        toml::from_str(text).map_err(|e| format!("{REGISTRY_FILE} does not parse: {e}"))?;
    if registry.binaries.is_empty() {
        return Err(format!("{REGISTRY_FILE} registers no binary"));
    }
    for entry in &registry.binaries {
        entry.validate()?;
    }
    Ok(registry)
}

/// Read the registry at `path`.
///
/// What: opened `O_NOFOLLOW | O_NONBLOCK` (a symlink fails, a FIFO cannot
/// stall the daemon, as #8540), required to be a regular file of at most
/// 64 KiB, then [`parse_registry`]. A missing file is `RegistryMissing`;
/// every other failure is `RegistryInvalid`.
/// Test: `a_missing_registry_is_refused_caller_unproven`.
pub fn load_registry(path: &Path) -> Result<TaCallerRegistry, Refusal> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let invalid = |why: String| Refusal::new(UnprovenReason::RegistryInvalid, None, why);
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Refusal::new(
                UnprovenReason::RegistryMissing,
                None,
                format!("no ta caller registry at {}", path.display()),
            ),
            _ => invalid(format!("{} could not be opened: {e}", path.display())),
        })?;
    let meta = file
        .metadata()
        .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
    if !meta.is_file() || meta.len() > REGISTRY_MAX_BYTES {
        return Err(invalid(format!(
            "{} is not a regular file of at most {REGISTRY_MAX_BYTES} bytes",
            path.display()
        )));
    }
    let mut text = String::new();
    (&mut file)
        .take(REGISTRY_MAX_BYTES)
        .read_to_string(&mut text)
        .map_err(|e| invalid(format!("{} could not be read: {e}", path.display())))?;
    parse_registry(&text).map_err(invalid)
}

/// The process reads the proof needs, behind a seam so the decision logic is
/// tested on every OS without real processes (#13316).
pub trait TaProbe {
    /// `pid`'s parent and start time.
    fn facts(&self, pid: u32) -> Result<ProcessFacts, String>;
    /// The executable `pid` runs, as the kernel reports it.
    fn exe(&self, pid: u32) -> Result<PathBuf, String>;
    /// `path` with every symlink and `..` resolved.
    fn canonical(&self, path: &Path) -> Result<PathBuf, String>;
    /// The lowercase hex sha256 of the executable `pid` runs from `exe`.
    fn exe_sha256(&self, pid: u32, exe: &Path) -> Result<String, String>;
    /// The argv of `pid`, as the kernel reports it.
    fn argv(&self, pid: u32) -> Result<Vec<String>, String>;
    /// Whether this host checks code signatures (macOS only).
    fn checks_signatures(&self) -> bool;
    /// Run the bounded `codesign -v -R=<requirement> <pid>` check.
    fn signature(&self, pid: u32, requirement: &str) -> CodesignRun;
}

/// The production [`TaProbe`] over this host's process table and files.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsTaProbe;

impl TaProbe for OsTaProbe {
    fn facts(&self, pid: u32) -> Result<ProcessFacts, String> {
        process_facts(pid)
    }

    fn exe(&self, pid: u32) -> Result<PathBuf, String> {
        OsProcessTable.executable(pid).map_err(|e| e.to_string())
    }

    fn canonical(&self, path: &Path) -> Result<PathBuf, String> {
        std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn exe_sha256(&self, pid: u32, exe: &Path) -> Result<String, String> {
        // #13316: on Linux hash the inode the process runs, not the path,
        // so a file swapped in after exec is not what is hashed.
        let source = if cfg!(target_os = "linux") {
            PathBuf::from(format!("/proc/{pid}/exe"))
        } else {
            exe.to_path_buf()
        };
        sha256_file(&source)
    }

    fn argv(&self, pid: u32) -> Result<Vec<String>, String> {
        // #13316 D2: KERN_PROCARGS2 on macOS, /proc/<pid>/cmdline on Linux.
        OsProcessTable.argv(pid).map_err(|e| e.to_string())
    }

    fn checks_signatures(&self) -> bool {
        cfg!(target_os = "macos")
    }

    fn signature(&self, pid: u32, requirement: &str) -> CodesignRun {
        // #13316 D2 (a): the absolute codesign, argv only, no shell, bounded.
        let args = [
            "-v".to_string(),
            format!("-R={requirement}"),
            pid.to_string(),
        ];
        run_bounded(Path::new(CODESIGN), &args, CODESIGN_TIMEOUT)
    }
}

/// The lowercase hex sha256 of the regular file at `path`, streamed.
fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest as _, Sha256};
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// Write one audit line for `refusal` to the daemon log.
///
/// Why: every refusal is visible to the operator, once (#13316 AC). The
/// result route writes its channel audit record (`ChannelAudit::send_refused`,
/// kind `result`) beside it.
pub fn log_refusal(refusal: &Refusal) {
    tracing::warn!(
        code = refusal.reason.code(),
        pid = ?refusal.pid,
        detail = %refusal.detail,
        "ta caller unproven (#13316)"
    );
}

/// Prove `peer` against the registry under `home`, on this host.
///
/// Why: the one production entry point the result route calls.
/// What: [`prove_with`] over [`load_registry`] at [`registry_path`],
/// [`OsTaProbe`] and [`log_refusal`]. Blocking.
/// Test: `prove_with`'s cases.
pub fn prove(home: &Path, peer: TaPeer) -> TaCaller {
    let registry = registry_path(home)
        .map_err(|why| Refusal::new(UnprovenReason::RegistryMissing, None, why))
        .and_then(|path| load_registry(&path));
    prove_with(peer, registry, &OsTaProbe, &log_refusal)
}

/// Re-prove `proven` after the request body was read (TOCTOU), on this host.
///
/// What: [`recheck_with`] over [`OsTaProbe`] and [`log_refusal`]. Blocking.
/// Test: `recheck_with`'s cases.
pub fn recheck(proven: &ProvenTa) -> TaCaller {
    recheck_with(proven, &OsTaProbe, &log_refusal)
}

/// [`prove`] over an injected registry, probe and audit sink.
///
/// What: `Proven` only when the peer is a kernel pid not reused since
/// accept, its canonical executable equals a registry entry's canonical
/// path, its argv passes [`ta_argv_ok`], that entry's pin (see
/// [`TaBinary::pin`]) verifies, and the start time is unchanged. Otherwise
/// `Unproven` with the failed check's reason; `audit` is called exactly
/// once per refusal and never on success. Registry errors are reported only
/// after the peer checks, so an HTTP request is always `Http`.
/// Test: `an_http_request_is_unproven`,
/// `a_socket_peer_without_a_pid_is_unproven`,
/// `a_peer_with_another_exe_is_refused_caller_unproven`,
/// `the_registered_ta_exe_with_its_pinned_hash_is_proven`,
/// `a_child_of_ta_is_refused_caller_unproven`,
/// `a_reused_pid_is_refused_caller_unproven`,
/// `a_sha256_mismatch_is_refused_caller_unproven`,
/// `a_signature_mismatch_is_refused_caller_unproven`,
/// `a_missing_registry_is_refused_caller_unproven`,
/// `an_unknown_registry_key_is_refused_caller_unproven`,
/// `a_peer_running_ta_ask_is_refused`, `a_codesign_timeout_refuses`,
/// `a_pid_reused_during_the_identity_check_is_refused`.
pub(crate) fn prove_with(
    peer: TaPeer,
    registry: Result<TaCallerRegistry, Refusal>,
    probe: &dyn TaProbe,
    audit: &dyn Fn(&Refusal),
) -> TaCaller {
    match verify(peer, registry, probe) {
        Ok(proven) => TaCaller::Proven(proven),
        Err(refusal) => {
            audit(&refusal);
            TaCaller::Unproven(refusal)
        }
    }
}

/// [`recheck`] over an injected probe and audit sink.
///
/// What: `Proven(proven)` again only when the pid still names the process
/// with `proven.start_time`, its canonical executable is still
/// `proven.exe`, its argv still passes [`ta_argv_ok`] (#13316 D2), and
/// `proven.identity` still verifies, followed by one more start-time read.
/// Any difference is `RecheckMismatch`, audited once.
/// Test: `a_recheck_after_the_exe_changed_is_refused_caller_unproven`,
/// `a_recheck_after_the_argv_changed_is_refused_caller_unproven`,
/// `a_recheck_after_the_identity_changed_is_refused`,
/// `a_recheck_of_the_same_process_stays_proven`.
pub(crate) fn recheck_with(
    proven: &ProvenTa,
    probe: &dyn TaProbe,
    audit: &dyn Fn(&Refusal),
) -> TaCaller {
    let pid = proven.pid;
    let check = || -> Result<(), String> {
        same_process(pid, proven.start_time, probe)?;
        let exe = probe.exe(pid).and_then(|e| probe.canonical(&e))?;
        if exe != proven.exe {
            return Err(format!("pid {pid} now runs {}", exe.display()));
        }
        ta_argv_ok(&probe.argv(pid)?, &exe, |p| probe.canonical(p))?;
        verify_identity(pid, &exe, &proven.identity, probe).map_err(|r| r.detail)?;
        same_process(pid, proven.start_time, probe)
    };
    match check() {
        Ok(()) => TaCaller::Proven(proven.clone()),
        Err(why) => {
            let refusal = Refusal::new(UnprovenReason::RecheckMismatch, Some(pid), why);
            audit(&refusal);
            TaCaller::Unproven(refusal)
        }
    }
}

/// The checks of [`prove_with`], in order, stopping at the first miss.
fn verify(
    peer: TaPeer,
    registry: Result<TaCallerRegistry, Refusal>,
    probe: &dyn TaProbe,
) -> Result<ProvenTa, Refusal> {
    use UnprovenReason as R;
    let (pid, seen_at) = match peer {
        TaPeer::Http => {
            return Err(Refusal::new(
                R::Http,
                None,
                "the request came over HTTP, which carries no kernel-verified caller",
            ));
        }
        TaPeer::Socket(RepairPeer::Unproven(why)) => {
            return Err(Refusal::new(R::NoPeerPid, None, why));
        }
        TaPeer::Socket(RepairPeer::Kernel { pid, seen_at }) => (pid, seen_at),
    };
    let at = Some(pid);
    // #8531: the shared reused-pid check.
    let start_time = peer_start_time(pid, seen_at, |p| probe.facts(p)).map_err(|e| match e {
        PeerPidError::Unreadable(why) => Refusal::new(R::ProcessUnreadable, at, why),
        PeerPidError::Reused(why) => Refusal::new(R::ReusedPid, at, why),
    })?;
    // #13316: the peer's own executable only; no ancestor walk.
    let exe = probe
        .exe(pid)
        .and_then(|e| probe.canonical(&e))
        .map_err(|why| Refusal::new(R::ExeUnreadable, at, why))?;
    let registry = registry.map_err(|r| Refusal { pid: at, ..r })?;
    let entry = registry
        .binaries
        .iter()
        .find(|b| probe.canonical(&b.path).is_ok_and(|p| p == exe))
        .ok_or_else(|| {
            Refusal::new(
                R::PathMismatch,
                at,
                format!(
                    "pid {pid} runs {}, which is not a registered ta binary",
                    exe.display()
                ),
            )
        })?;
    // #13316 D2: the role pin, `<exe> ask-daemon <id>`.
    let argv = probe
        .argv(pid)
        .map_err(|why| Refusal::new(R::ArgvUnreadable, at, why))?;
    ta_argv_ok(&argv, &exe, |p| probe.canonical(p))
        .map_err(|why| Refusal::new(R::ArgvMismatch, at, why))?;
    let identity = entry
        .pin(probe.checks_signatures())
        .map_err(|why| Refusal::new(R::IdentityUnavailable, at, why))?;
    verify_identity(pid, &exe, &identity, probe)?;
    // #13316 D2: codesign and the hash re-resolve the pid; the same start
    // time afterwards bounds the pid-reuse window (see ta_caller_codesign).
    same_process(pid, start_time, probe).map_err(|why| Refusal::new(R::ReusedPid, at, why))?;
    Ok(ProvenTa {
        pid,
        exe,
        identity,
        start_time,
    })
}

/// `Ok` when `pid` still names the process that started at `start_time`.
fn same_process(pid: u32, start_time: u64, probe: &dyn TaProbe) -> Result<(), String> {
    let now = probe.facts(pid)?.start_time;
    if now == start_time {
        Ok(())
    } else {
        Err(format!(
            "pid {pid} now names another process (started {now}, not {start_time})"
        ))
    }
}

/// `Ok` when the running `pid` (executable `exe`) carries `identity`.
fn verify_identity(
    pid: u32,
    exe: &Path,
    identity: &TaIdentity,
    probe: &dyn TaProbe,
) -> Result<(), Refusal> {
    use UnprovenReason as R;
    let at = Some(pid);
    match identity {
        TaIdentity::Sha256(pinned) => {
            let actual = probe
                .exe_sha256(pid, exe)
                .map_err(|why| Refusal::new(R::IdentityUnavailable, at, why))?;
            if actual.eq_ignore_ascii_case(pinned) {
                Ok(())
            } else {
                Err(Refusal::new(
                    R::HashMismatch,
                    at,
                    format!(
                        "{} has sha256 {actual}, not the pinned {pinned}",
                        exe.display()
                    ),
                ))
            }
        }
        TaIdentity::Signed {
            team_id,
            identifier,
        } => {
            let requirement = TaIdentity::requirement(team_id, identifier);
            codesign_verdict(probe.signature(pid, &requirement)).map_err(|(reason, why)| {
                Refusal::new(reason, at, format!("pid {pid}, `{requirement}`: {why}"))
            })
        }
    }
}

#[cfg(test)]
#[path = "ta_caller_proof_tests.rs"]
mod ta_caller_proof_tests;
