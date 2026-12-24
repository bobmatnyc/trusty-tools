//! The credential access audit trail: its record and its file (#4567).
//!
//! Why: DOC-45 §9 (C-7.7, C-7.9, C-7.12) and owner Q2 — every credential
//! access is recorded per call, in one stream whose discriminator is
//! `credential_access`. The server is on demand and exits when idle (ruling
//! 28), so nothing resident could flush a buffer later: each record is
//! written and synced before the reply.
//! What: [`AuditRecord`], typed fields only — no value and no free text; a
//! vault, key or project root appears only after the server validated or
//! derived it. The crate-private `AuditSink` appends one JSON line per record
//! to [`ServerSettings::audit_log`](super::ServerSettings::audit_log): a 0600
//! file in a 0700 directory, both created with their mode, opened
//! `O_APPEND | O_NOFOLLOW` and judged on the open descriptor by the #9326 file
//! backend's mode, owner and symlink rule. It is never truncated; once it
//! reaches the size cap it is renamed to `<log>.1` the next time it is opened.
//! Which calls write records, and when, is `gate`'s job.
//! Test: `audit_tests.rs` — `audit_record_round_trips_a_pid_and_an_unknown_reason`,
//! `audit_sink_creates_0600_in_0700_and_refuses_a_wrong_mode`,
//! `audit_sink_rotates_at_open_and_never_truncates`.
//!
//! # Spec References
//! - DOC-45 §9 C-7.7, C-7.9, C-7.12 (`docs/specs/DOC-45-credential-authority-model.md`)

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use super::errors::ErrorKind;
use crate::api::{BackendId, BridgeSource, SecretKey, SecretsError, VaultName};
use crate::store::file::{self, Kind};

/// The one audit stream's discriminator (owner Q2).
pub const AUDIT_STREAM: &str = "credential_access";

/// Which stream a record belongs to. There is one today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AuditStream {
    /// [`AUDIT_STREAM`].
    CredentialAccess,
}

/// The audited `secrets.*` method. A direct `scopes` and `doctor` are never
/// audited.
///
/// What: serialized as the method's wire name. A name this build does not
/// know decodes as [`AuditMethod::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum AuditMethod {
    /// `secrets.set`.
    #[serde(rename = "secrets.set")]
    Set,
    /// `secrets.delete`.
    #[serde(rename = "secrets.delete")]
    Delete,
    /// `secrets.copy`, one record per key.
    #[serde(rename = "secrets.copy")]
    Copy,
    /// `secrets.list`, denials only.
    #[serde(rename = "secrets.list")]
    List,
    /// `secrets.grant`, one record per granted key, or one deny (#9070).
    #[serde(rename = "secrets.grant")]
    Grant,
    /// `secrets.resolve`, one record per key resolved or refused (#9070).
    #[serde(rename = "secrets.resolve")]
    Resolve,
    /// `secrets.revoke`, one record per call (#9070).
    #[serde(rename = "secrets.revoke")]
    Revoke,
    /// `secrets.set_agents_may_use`: one allow record before the backend
    /// call, then a deny if that call fails; one deny for a refusal (#9070).
    #[serde(rename = "secrets.set_agents_may_use")]
    SetAgentsMayUse,
    /// `secrets.scopes`, through the console bridge only: one record per
    /// call (#9067, Ddf).
    #[serde(rename = "secrets.scopes")]
    Scopes,
    /// `secrets.bridge.backends`, the copy dialog's backend list: one record
    /// per call (#9067 P1). It has no direct method.
    #[serde(rename = "secrets.backends")]
    Backends,
    /// `secrets.ticket.mint`: one record per mint or refusal, written
    /// before the ticket is stored (#10459 PR1).
    #[serde(rename = "secrets.ticket.mint")]
    TicketMint,
    /// A ticket voided unredeemed, by `secrets.ticket.void` or by the
    /// server (#10459 PR1). A void that found nothing writes none.
    #[serde(rename = "secrets.ticket.void")]
    TicketVoid,
    /// A ticket a `set` or local `copy` consumed, written before the
    /// write it allows (#10459 PR1). It has no wire method.
    #[serde(rename = "secrets.ticket.redeem")]
    TicketRedeem,
    /// `secrets.unlock`: one record per call, written before the grant
    /// opens (#10524).
    #[serde(rename = "secrets.unlock")]
    Unlock,
    /// `secrets.lock`: one record per call; `grant_drop: revoked` when it
    /// ended a live grant (#10524).
    #[serde(rename = "secrets.lock")]
    Lock,
    /// An unlock grant that ended without `secrets.lock`: expiry, sleep,
    /// logout or a fault, named by `grant_drop` (#10524). No wire method.
    #[serde(rename = "secrets.unlock.drop")]
    GrantDrop,
    /// `secrets.migrate`: one record per call, naming the step, counts and
    /// key names in `migration` (#10524).
    #[serde(rename = "secrets.migrate")]
    Migrate,
    /// `secrets.vault_preview`: one record per call (#14103).
    #[serde(rename = "secrets.vault_preview")]
    VaultPreview,
    /// `secrets.vault_apply`: one record per call (#14103).
    #[serde(rename = "secrets.vault_apply")]
    VaultApply,
    /// A method a newer server audits. Never written by this build.
    #[serde(other)]
    Other,
}

/// Where a `secrets.resolve` value came from (#10524).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ServedFrom {
    /// Read while an unlock grant was live: answered from, or filled into,
    /// the grant's cache.
    Grant,
    /// A source a newer server records. Never written by this build.
    #[serde(other)]
    Other,
}

/// Whether the access was allowed and completed, or refused or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AuditDecision {
    /// The operation was allowed and succeeded.
    Allow,
    /// The operation was refused or failed; the record's reason says why.
    Deny,
}

/// A denial's reason: an [`ErrorKind::as_str`] wire string.
///
/// Why: the same closed vocabulary the error reply carries, so a record can
/// never hold text a caller sent. Decoding accepts any string, so a log
/// written by a newer server with a newer kind still reads.
/// Test: `audit_record_round_trips_a_pid_and_an_unknown_reason`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AuditReason(String);

impl AuditReason {
    /// The wire string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The kind, or `None` for a kind this build does not know.
    pub fn kind(&self) -> Option<ErrorKind> {
        ErrorKind::from_wire(&self.0)
    }
}

impl From<ErrorKind> for AuditReason {
    fn from(kind: ErrorKind) -> Self {
        Self(kind.as_str().to_owned())
    }
}

/// Where a console bridge call's `agent_parent` came from (#9066).
///
/// What: the console's [`BridgeSource`], or `malformed` when the bridge
/// assertion did not decode or contradicted its source. A direct call
/// carries none. A source this build does not know decodes as
/// [`AuditSource::Other`].
/// Test: `bridge_call_is_audited_allow_and_deny`,
/// `bridge_malformed_assertion_is_refused_and_audited`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AuditSource {
    /// The client's pid was found and its ancestry read.
    Mapped,
    /// No pid could be found for the client.
    Unmappable,
    /// The client's pid was found but its ancestry could not be read.
    Unreadable,
    /// The bridge assertion was missing, did not decode, or contradicted
    /// its source.
    Malformed,
    /// A source a newer server records. Never written by this build.
    #[serde(other)]
    Other,
}

impl From<BridgeSource> for AuditSource {
    fn from(source: BridgeSource) -> Self {
        match source {
            BridgeSource::Mapped => Self::Mapped,
            BridgeSource::Unmappable => Self::Unmappable,
            // Exhaustive: `BridgeSource` is this crate's, so a new variant
            // fails the build here until it has its own audit source.
            BridgeSource::Unreadable => Self::Unreadable,
        }
    }
}

/// One line of the audit log.
///
/// Why: see the module docs. Every field is typed; none can carry a value.
/// What: `vault`, `key`, `backend` and `project_root` are `None` when the
/// call was refused before the server knew them (an undecodable request has
/// none). `caller_pid` is the socket peer's pid as the kernel reported it
/// (#9070), `None` when the kernel reported none. #9070 slice 3:
/// `agents_allowed` is the flag value a `secrets.set_agents_may_use` call
/// asked for, and `agent_parent` whether the caller's ancestry has a Claude
/// Code process, on `grant`, `resolve` and flag-set records once judged.
/// #9066: on a console bridge call, every record also carries `source`, and
/// `agent_parent` is the console's assertion; a direct call's record omits
/// `source`, so its line is unchanged. #10386: `default_policy` marks an
/// agent's grant or resolve allowed by the absence of a deny. Unknown fields are ignored and missing optional fields default, so old
/// and new readers and writers interoperate.
/// Test: `audit_record_round_trips_a_pid_and_an_unknown_reason`,
/// `audit_flag_record_round_trips_and_an_older_record_decodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AuditRecord {
    /// Seconds since the Unix epoch.
    pub ts: u64,
    /// Always [`AuditStream::CredentialAccess`] today.
    pub stream: AuditStream,
    /// The method called.
    pub method: AuditMethod,
    /// Allowed or denied.
    pub decision: AuditDecision,
    /// Why it was denied; `None` when allowed.
    #[serde(default)]
    pub reason: Option<AuditReason>,
    /// The vault named, once decoded.
    #[serde(default)]
    pub vault: Option<VaultName>,
    /// The key named, once decoded.
    #[serde(default)]
    pub key: Option<SecretKey>,
    /// The backend written to, once resolved.
    #[serde(default)]
    pub backend: Option<BackendId>,
    /// The project's checkout root, once resolved.
    #[serde(default)]
    pub project_root: Option<PathBuf>,
    /// The calling process: the socket peer's pid (#9070).
    #[serde(default)]
    pub caller_pid: Option<u32>,
    /// The `allowed` value a deny-change call asked for (#9070, #10386).
    #[serde(default)]
    pub agents_allowed: Option<bool>,
    /// Whether the caller had a Claude Code ancestor, once judged (#9070).
    #[serde(default)]
    pub agent_parent: Option<bool>,
    /// Where a bridge call's `agent_parent` came from; `None` for a direct
    /// call, and then not written (#9066).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<AuditSource>,
    /// `true` on a `grant` or `resolve` allow record for a caller under
    /// Claude Code: the key was allowed because no deny names it (#10386).
    /// `None` otherwise, and then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_policy: Option<bool>,
    /// `true` on a `set` or `copy` record (and the deny changes it made) of a
    /// caller that passed the Architect launch-record check, so an agent's
    /// write of a denied key is told apart (#10459 P1). `None` otherwise, and
    /// then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architect: Option<bool>,
    /// Why an agent caller was not granted the Architect exemption, when a
    /// record directory is known (#10459). Names no pid, path or value.
    /// `None` otherwise, and then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architect_refusal: Option<super::architect::ArchitectRefusal>,
    /// The main-thread ticket a `secrets.ticket.*` record is about
    /// (#10459 PR1). `None` otherwise, and then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<super::ticket::TicketAudit>,
    /// Where a named `secrets.copy` read its key (#10998): the source
    /// backend and the store-native name, never a value. `None` otherwise,
    /// and then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_source: Option<super::copy_source::CopySourceAudit>,
    /// On a `backend_timeout` deny: how long the timed-out backend call
    /// waited, and whether it was refused at once (#11215). `None`
    /// otherwise, and then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_wait: Option<BackendWait>,
    /// On a `secrets.resolve` record through `secrets.gate`: the host the
    /// gate's `--host` names, pinned by the ssh key's forced command (#11464).
    /// `None` on every local call, and then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// On a `secrets.gate` record: the label the remote frame claimed,
    /// recorded and never trusted (#11464). `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_agent: Option<RemoteAgent>,
    /// On a `secrets.gate` record: the `<owner>/<repo>` the frame named,
    /// once validated (#11464). `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_project: Option<String>,
    /// On a `secrets.lock` or `secrets.unlock.drop` record: why the unlock
    /// grant ended (#10524). `None` otherwise, and then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_drop: Option<crate::store::grant_cache::DropReason>,
    /// On a `secrets.resolve` record read under a live unlock grant:
    /// `grant` (#10524). `None` otherwise, and then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_from: Option<ServedFrom>,
    /// On a `secrets.migrate` record: the step, its counts and key names,
    /// and a failed step's fixed reason (#10524). Never a value. `None`
    /// otherwise, and then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<MigrationAudit>,
    /// On the extra record a call writes when a Keychain read fell back
    /// from a corrupt vault blob: the source it read (#11738). Never a
    /// value. `None` otherwise, and then not written. #11786: this build
    /// never sets it; kept so older logs still decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_fallback: Option<crate::store::BlobFallback>,
    /// On a mirrored `secrets.set` record: each store's outcome and reason
    /// code (#14103, design §2.4). Never a value. Empty otherwise, and then
    /// not written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backends: Vec<crate::api::methods::BackendResult>,
}

/// What one `secrets.migrate` call did (#10524).
///
/// Test: `migrate_records_counts_and_names_never_values`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MigrationAudit {
    /// The step.
    pub step: crate::api::methods::MigrateStep,
    /// Whether it was a dry run.
    pub dry_run: bool,
    /// Items moved or deleted.
    pub items: usize,
    /// The `vault/key` names of the value items.
    pub keys: Vec<String>,
    /// A failed step's reason: fixed text naming items, never a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

/// The agent label a remote frame claimed (#11464).
///
/// Why: the Studio cannot read the remote host's process tree, so the label
/// is the remote side's word; `verified: false` keeps any reader from taking
/// it for an identity.
/// What: the label, validated to `[A-Za-z0-9._-]{1,64}`, and `verified`,
/// which this build always writes `false`.
/// Test: `gate_resolve_of_an_open_key_returns_it_with_a_remote_record`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RemoteAgent {
    /// The claimed label.
    pub label: String,
    /// Always `false`: nothing on this host verified the label.
    pub verified: bool,
}

impl RemoteAgent {
    /// An unverified `label`.
    pub fn unverified(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            verified: false,
        }
    }
}

/// How a timed-out backend call ended (#11215).
///
/// Why: a `backend_timeout` row could not tell a call that waited out its
/// whole limit (an unanswered prompt, a slow `securityd`) from one cut short
/// by earlier calls in the same request, or from one refused at once because
/// an earlier call on its item still hangs.
/// What: the backend id, the wait in milliseconds, and the refusal flag.
/// Test: `server_keychain_timeout_reply_and_audit_name_the_wait_then_the_refusal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BackendWait {
    /// The backend id, e.g. `keychain`.
    pub backend: String,
    /// How long the call waited, in milliseconds; zero when it never started.
    pub waited_ms: u64,
    /// `true` when the call was refused at once because an earlier,
    /// abandoned call on the same item is still running.
    pub abandoned_item: bool,
}

impl From<crate::store::timeout_note::TimeoutNote> for BackendWait {
    fn from(note: crate::store::timeout_note::TimeoutNote) -> Self {
        Self {
            backend: note.backend,
            waited_ms: u64::try_from(note.waited.as_millis()).unwrap_or(u64::MAX),
            abandoned_item: note.abandoned_item,
        }
    }
}

impl AuditRecord {
    /// A record for `method` with no subject: allowed when `denied` is
    /// `None`, otherwise denied with that kind as the reason.
    pub fn new(ts: u64, method: AuditMethod, denied: Option<ErrorKind>) -> Self {
        Self {
            ts,
            stream: AuditStream::CredentialAccess,
            method,
            decision: match denied {
                None => AuditDecision::Allow,
                Some(_) => AuditDecision::Deny,
            },
            reason: denied.map(AuditReason::from),
            vault: None,
            key: None,
            backend: None,
            project_root: None,
            caller_pid: None,
            agents_allowed: None,
            agent_parent: None,
            source: None,
            default_policy: None,
            architect: None,
            architect_refusal: None,
            ticket: None,
            copy_source: None,
            backend_wait: None,
            host: None,
            remote_agent: None,
            remote_project: None,
            grant_drop: None,
            served_from: None,
            migration: None,
            blob_fallback: None,
            backends: Vec::new(),
        }
    }

    /// This record with `caller_pid` set.
    pub fn with_caller_pid(mut self, pid: Option<u32>) -> Self {
        self.caller_pid = pid;
        self
    }
}

/// The audit log file, opened per call.
///
/// What: holds the path and the cap only. The mutex serializes opens, so one
/// thread's rotation never races another's. A record written through a
/// handle opened before a rotation lands in `<log>.1`: kept, not lost.
#[derive(Debug)]
pub(crate) struct AuditSink {
    path: PathBuf,
    max_bytes: u64,
    opening: Mutex<()>,
    /// Fail every append of this method's records; tests only (#10459).
    #[cfg(test)]
    fail_method: Mutex<Option<AuditMethod>>,
}

/// An open, checked audit file that records can be appended to.
#[derive(Debug)]
pub(crate) struct AuditFile {
    file: File,
    #[cfg(test)]
    fail_method: Option<AuditMethod>,
}

impl AuditSink {
    pub(crate) fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self {
            path,
            max_bytes,
            opening: Mutex::new(()),
            #[cfg(test)]
            fail_method: Mutex::new(None),
        }
    }

    /// Make every later append of a `method` record fail, so one record
    /// can fail while the others land (#10459 PR1 fix round).
    #[cfg(test)]
    pub(crate) fn fail_appends_of(&self, method: AuditMethod) {
        *self
            .fail_method
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(method);
    }

    /// Create or check the directory, rotate a full log, and open it.
    ///
    /// What: the parent is created 0700 (with missing ancestors) or checked;
    /// an existing log is `lstat`-judged as a 0600 file and, at or past the
    /// cap, renamed over `<log>.1`. The log is then opened append-only,
    /// created 0600 when absent, never following a symlink, and the open
    /// descriptor is judged again, so a swap between the checks is caught.
    /// #4567: after a create or a rotation the directory is fsynced, so the
    /// first record survives a power loss. A non-empty log whose last byte
    /// is not `\n` gets one first, so a torn line never swallows the next
    /// record.
    ///
    /// # Errors
    ///
    /// [`SecretsError::StorageRefused`] for a symlink, a wrong mode or
    /// another owner; [`SecretsError::Io`] for anything else.
    ///
    /// Test: `audit_sink_creates_0600_in_0700_and_refuses_a_wrong_mode`,
    /// `audit_sink_rotates_at_open_and_never_truncates`,
    /// `audit_sink_ends_a_torn_line_before_the_next_record`.
    pub(crate) fn open(&self) -> Result<AuditFile, SecretsError> {
        let _opening = self.opening.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = self.path.parent().unwrap_or(Path::new("."));
        file::create_dir(dir, true)?;
        let existed = self.rotate_if_full(dir)?;
        let mut handle = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
            .map_err(|source| file::open_failure(&self.path, source))?;
        let meta = handle.metadata().map_err(|source| SecretsError::Io {
            path: self.path.clone(),
            source,
        })?;
        file::judge(&self.path, &meta, Kind::File)?;
        let io = |source: std::io::Error| SecretsError::Io {
            path: self.path.clone(),
            source,
        };
        if !existed {
            // #4567: a new directory entry is durable only once synced.
            file::sync_dir(dir)?;
        }
        if meta.len() > 0 {
            // The read leaves the descriptor at end-of-file, where the next
            // append lands; macOS checks `RLIMIT_FSIZE` against this offset.
            let mut last = [0u8; 1];
            handle.seek(SeekFrom::End(-1)).map_err(io)?;
            handle.read_exact(&mut last).map_err(io)?;
            if last != *b"\n" {
                // #4567: end a torn line, so the next record parses.
                handle.write_all(b"\n").map_err(io)?;
            }
        }
        Ok(AuditFile {
            file: handle,
            #[cfg(test)]
            fail_method: *self
                .fail_method
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        })
    }

    /// Rename a log at or past the cap to `<log>.1`, replacing the old one.
    /// `Ok(true)` when a log is still at the path afterwards.
    fn rotate_if_full(&self, dir: &Path) -> Result<bool, SecretsError> {
        let meta = match fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(source) => {
                return Err(SecretsError::Io {
                    path: self.path.clone(),
                    source,
                });
            }
        };
        file::judge(&self.path, &meta, Kind::File)?;
        if meta.len() < self.max_bytes {
            return Ok(true);
        }
        let mut rotated = self.path.clone().into_os_string();
        rotated.push(".1");
        fs::rename(&self.path, &rotated).map_err(|source| SecretsError::Io {
            path: self.path.clone(),
            source,
        })?;
        file::sync_dir(dir)?;
        Ok(false)
    }
}

impl AuditFile {
    /// Append `record` as one JSON line in a single write, then sync it.
    ///
    /// # Errors
    ///
    /// Any serialization, write or sync failure; the caller decides what a
    /// failure means (see `gate`).
    pub(crate) fn append(&mut self, record: &AuditRecord) -> std::io::Result<()> {
        #[cfg(test)]
        if self.fail_method == Some(record.method) {
            return Err(std::io::Error::other("injected append failure"));
        }
        let mut line = serde_json::to_vec(record).map_err(std::io::Error::other)?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.file.sync_data()
    }
}
