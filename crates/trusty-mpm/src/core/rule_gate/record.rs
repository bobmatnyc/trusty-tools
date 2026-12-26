//! The admission record: what passed, written on a pass only.
//!
//! What: one file, `<policy>/admission.json`. It is not signed. It does not
//! show that the artifact was built from the candidate.
//! Test: this file's unit tests; `an_old_record_does_not_survive_a_refusal`.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write as _};
use std::path::Path;

use serde::Serialize;

use super::error::{GateError, tool};
use super::policy::{Input, Ruleset};
use super::policy_files::sha256_hex;
use super::signature::Verified;

/// The record's file name inside the policy folder.
pub const RECORD_FILE: &str = "admission.json";

/// One input with the results of both commits.
#[derive(Debug, Clone, Serialize)]
pub struct ResultRow {
    pub(super) input: Input,
    /// The baseline's result.
    pub baseline: i64,
    /// The candidate's result.
    pub candidate: i64,
}

/// Everything a pass was decided on.
#[derive(Debug, Clone, Serialize)]
pub struct Admission {
    pub format: &'static str,
    pub project: String,
    pub ruleset_version: u64,
    pub candidate: String,
    pub baseline: String,
    pub head: Option<String>,
    pub artifact_sha256: Option<String>,
    /// Exempt paths that differ from the baseline.
    pub changed_exempt: Vec<String>,
    pub ruleset_sha256: String,
    pub adapter: BTreeMap<String, String>,
    pub scenarios: BTreeMap<String, String>,
    pub signer: String,
    pub signer_fingerprint: String,
    /// RFC 3339, UTC.
    pub checked_at: String,
    pub results: Vec<ResultRow>,
}

impl Admission {
    pub(super) fn new(
        rules: &Ruleset,
        verified: &Verified,
        candidate: String,
        artifact_sha256: Option<String>,
        changed_exempt: Vec<String>,
        results: Vec<ResultRow>,
    ) -> Self {
        Self {
            format: "trusty-rules-record/1",
            project: rules.project.clone(),
            ruleset_version: rules.version,
            candidate,
            baseline: rules.baseline.clone(),
            head: rules.head.clone(),
            artifact_sha256,
            changed_exempt,
            ruleset_sha256: sha256_hex(&verified.bytes),
            adapter: rules.adapter.clone(),
            scenarios: rules.scenarios.clone(),
            signer: verified.principal.clone(),
            signer_fingerprint: verified.fingerprint.clone(),
            checked_at: chrono::Utc::now().to_rfc3339(),
            results,
        }
    }

    /// The one line a pass prints.
    pub fn pass_line(&self) -> String {
        format!(
            "PASS signer={} candidate={} artifact={}",
            self.signer_fingerprint,
            self.candidate,
            self.artifact_sha256.as_deref().unwrap_or("none")
        )
    }
}

/// Remove the record of `policy`; no record is fine, any other failure is not.
///
/// Test: `a_record_that_cannot_be_removed_is_a_tool_error`.
pub fn remove(policy: &Path) -> Result<(), GateError> {
    let path = policy.join(RECORD_FILE);
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(tool(format!(
            "cannot remove the old record {}: {e}",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// Write the record in one step, so a reader never sees half of it.
pub(super) fn write(policy: &Path, admission: &Admission) -> Result<(), GateError> {
    let path = policy.join(RECORD_FILE);
    let io = |e: std::io::Error| tool(format!("cannot write {}: {e}", path.display()));
    let mut text = serde_json::to_vec_pretty(admission)
        .map_err(|e| tool(format!("cannot encode the record: {e}")))?;
    text.push(b'\n');
    let mut file = tempfile::NamedTempFile::new_in(policy).map_err(io)?;
    file.write_all(&text).map_err(io)?;
    file.persist(&path).map_err(|e| io(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_that_cannot_be_removed_is_a_tool_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(remove(dir.path()).is_ok(), "no record is fine");
        let record = dir.path().join(RECORD_FILE);
        std::fs::write(&record, "{}").expect("write");
        remove(dir.path()).expect("removed");
        assert!(!record.exists());
        std::fs::create_dir(&record).expect("mkdir");
        assert_eq!(remove(dir.path()).expect_err("a folder").exit_code(), 2);
    }
}
