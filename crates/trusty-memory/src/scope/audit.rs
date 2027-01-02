//! The scope audit: one JSON object per classified call (#14699).
//!
//! Why: report mode is only useful if every call it would refuse, and every
//! External call, is on record with the caller's kernel-derived identity.
//! What: [`AuditRecord`] (the fixed field set), [`AuditSink`] (a test keeps
//! records in memory) and [`FileAudit`], which appends to
//! `<data dir>/logs/scope-audit.jsonl` and keeps one rotated generation
//! (`.1`) past [`ROTATE_BYTES`]. A write failure is logged, never raised: the
//! audit must not change the answer a caller gets.
//! Test: `audit_file_appends_one_json_line_per_record`.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// The size past which the audit file rotates to `.1`.
pub const ROTATE_BYTES: u64 = 64 * 1024 * 1024;

/// One classified call.
///
/// What: the field set and spelling of the audit interface. `claimed_*` are
/// the caller's own attribution fields (#14700) as it sent them; they label a
/// call and never decide scope, and are `null` until that attribution ships.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditRecord {
    /// RFC 3339 time of the decision.
    pub ts: String,
    /// `report` or `enforce`.
    pub mode: &'static str,
    /// The wire method; `tools/call:<tool>` for the envelope.
    pub method: String,
    /// The alias-resolved palace, when the call names one.
    pub palace: Option<String>,
    /// `bound`, `external` or `unknown`.
    pub class: &'static str,
    /// The kernel-reported peer pid.
    pub peer_pid: Option<u32>,
    /// The tm session root (Bound) or the allowlisted process (External).
    pub root_pid: Option<u32>,
    /// The palace tm bound the session to.
    pub bound_palace: Option<String>,
    /// `allow`, `would_deny` or `deny`.
    pub verdict: &'static str,
    /// Why.
    pub reason: String,
    /// The grant that allowed a foreign palace.
    pub grant_id: Option<String>,
    /// The caller's claimed session id (#14700), never trusted.
    pub claimed_session_id: Option<String>,
    /// The caller's claimed agent id (#14700), never trusted.
    pub claimed_agent_id: Option<String>,
}

/// Where audit records go.
pub trait AuditSink: Send + Sync + 'static {
    /// Record one decision. Never fails the call.
    fn record(&self, record: &AuditRecord);
}

/// The audit file under a data directory.
#[derive(Debug)]
pub struct FileAudit {
    path: PathBuf,
    lock: parking_lot::Mutex<()>,
}

impl FileAudit {
    /// The audit file for `data_dir`: `<data_dir>/logs/scope-audit.jsonl`.
    pub fn under(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("logs").join(super::SCOPE_AUDIT_FILE),
            lock: parking_lot::Mutex::new(()),
        }
    }

    /// The file this sink appends to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn append(&self, line: &[u8]) -> std::io::Result<()> {
        let _held = self.lock.lock();
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() >= ROTATE_BYTES) {
            std::fs::rename(&self.path, self.path.with_extension("jsonl.1"))?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line)
    }
}

impl AuditSink for FileAudit {
    fn record(&self, record: &AuditRecord) {
        let mut line = match serde_json::to_vec(record) {
            Ok(line) => line,
            Err(e) => {
                tracing::warn!(error = %e, "scope audit: encode a record");
                return;
            }
        };
        line.push(b'\n');
        if let Err(e) = self.append(&line) {
            tracing::warn!(path = %self.path.display(), error = %e, "scope audit: append");
        }
    }
}
