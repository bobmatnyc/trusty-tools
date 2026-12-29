//! The admission record: what passed, written on a pass only.
//!
//! What: one file, `<policy>/admission.json`. It is not signed. It does not
//! show that the artifact was built from the candidate.
//! Test: this file's unit tests; `an_old_record_does_not_survive_a_refusal`.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write as _};
use std::path::Path;

use serde::Serialize;

use super::approval::Change;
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

/// The rule changes a pass admitted in a project with exact approvals.
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalNote {
    /// Of `approval.toml`; none when no rule changed.
    pub sha256: Option<String>,
    /// `SHA256:...` of the key that signed it.
    pub signer_fingerprint: Option<String>,
    pub changes: Vec<Change>,
}

/// A pass without a new approval: back to the previous version of the pin.
#[derive(Debug, Clone, Serialize)]
pub struct RollbackNote {
    /// The commit whose protected files the candidate has.
    pub previous: String,
    /// The approver, who has to be told. The gate tells nobody.
    pub tell_approver: String,
    /// From the pinned baseline to the candidate.
    pub changes: Vec<Change>,
}

/// Why the rule changes of a pass were allowed.
#[derive(Debug)]
pub(super) enum Basis {
    /// Judged by results; the project has no pin.
    Results,
    Approval(ApprovalNote),
    Rollback(RollbackNote),
}

/// Everything a pass was decided on.
#[derive(Debug, Clone, Serialize)]
pub struct Admission {
    pub format: &'static str,
    /// `exact`, `rollback` or `results-only`.
    pub mode: &'static str,
    pub project: String,
    pub ruleset_version: u64,
    pub candidate: String,
    /// The pinned one, also in a rollback.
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
    /// In a rollback the old results are those of the previous version.
    pub results: Vec<ResultRow>,
    /// Only with mode `exact` (record format 2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalNote>,
    /// Only with mode `rollback` (record format 2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollback: Option<RollbackNote>,
}

impl Admission {
    pub(super) fn new(
        rules: &Ruleset,
        verified: &Verified,
        [baseline, candidate]: [String; 2],
        artifact_sha256: Option<String>,
        changed_exempt: Vec<String>,
        results: Vec<ResultRow>,
        basis: Basis,
    ) -> Self {
        let (format, mode, approval, rollback) = match basis {
            Basis::Results => ("trusty-rules-record/1", "results-only", None, None),
            Basis::Approval(note) => ("trusty-rules-record/2", "exact", Some(note), None),
            Basis::Rollback(note) => ("trusty-rules-record/2", "rollback", None, Some(note)),
        };
        Self {
            format,
            mode,
            project: rules.project.clone(),
            ruleset_version: rules.version,
            candidate,
            baseline,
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
            approval,
            rollback,
        }
    }

    /// The one line a pass prints.
    ///
    /// What: ends with `mode=results-only`, with `mode=exact approval=...
    /// approval_signer=...` or with `mode=rollback previous=...`.
    /// Test: `the_exact_approved_change_passes`,
    /// `an_exact_rollback_passes_and_says_so`,
    /// `without_a_pin_only_the_flag_checks_results`.
    pub fn pass_line(&self) -> String {
        let mut basis = String::new();
        if let Some(note) = &self.approval {
            basis = format!(
                " approval={} approval_signer={}",
                note.sha256.as_deref().unwrap_or("none"),
                note.signer_fingerprint.as_deref().unwrap_or("none")
            );
        }
        if let Some(note) = &self.rollback {
            basis = format!(" previous={}", note.previous);
        }
        format!(
            "PASS signer={} candidate={} artifact={} mode={}{basis}",
            self.signer_fingerprint,
            self.candidate,
            self.artifact_sha256.as_deref().unwrap_or("none"),
            self.mode
        )
    }

    /// What a person has to do after this pass; only a rollback has one.
    ///
    /// Test: `an_exact_rollback_passes_and_says_so`.
    pub fn notice(&self) -> Option<String> {
        self.rollback.as_ref().map(|note| {
            format!(
                "NOTE: rollback to {} without a new approval. Tell the approver {}: \
                 this command tells nobody.",
                note.previous, note.tell_approver
            )
        })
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
