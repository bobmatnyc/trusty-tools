//! Whether each stored trusty-secrets Keychain item's access rule still names
//! the current trusty-secrets binary (#12479, AC1 stored-ACL check, AC3 count).
//!
//! Why: an item whose decrypt ACL does not trust the running binary raises a
//! Keychain prompt on its next read; a rebuild that changes the binary should
//! be visible before that prompt, not discovered through it.
//! What: [`check`] lists the trusty-secrets items an [`AclSource`] holds,
//! reads each item's ACL entries, and judges each with [`judge`] into an
//! [`AclVerdict`]; [`AclReport`] carries the rows and their [`AclCounts`].
//! The check is read-only: [`AclSource`] has no write, delete or re-pin call,
//! and an error is [`AclVerdict::CouldNotCheck`] for that item, or
//! [`AclOutcome::CouldNotCheck`] for the whole run, never a match or a
//! mismatch. [`check_stored_acls`] runs it over the OS Keychain on macOS and
//! is [`AclOutcome::Unsupported`] elsewhere.
//!
//! #12479 (owner ruling Dpe, "Public deprecated call only: compare app paths
//! (weaker check)"): the check compares trusted-application PATHS only, not
//! code-signing identity. A rebuilt ad-hoc binary at the same path reads as a
//! match although macOS may still prompt for it, because the ACL's requirement
//! is the old build's cdhash.
//! Test: `acl_check_tests.rs` beside this file.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::vault_blob::ItemId;

/// One ACL entry of an item, as far as the check needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AclEntry {
    /// Whether the entry authorizes decrypt (the read that prompts), directly
    /// or through the "any" authorization.
    pub(crate) decrypt: bool,
    /// The trusted-application paths; `None` means any application.
    pub(crate) apps: Option<Vec<PathBuf>>,
}

/// The read-only seam over a keychain: list items, read one item's ACL.
///
/// What: no method writes, deletes or prompts; an error is fixed text that
/// names no value. Tests give a fake.
pub(crate) trait AclSource {
    /// Every generic-password item in the keychain; service and account only.
    fn items(&self) -> Result<Vec<ItemId>, String>;
    /// The ACL entries of `id`.
    fn acls(&self, id: &ItemId) -> Result<Vec<AclEntry>, String>;
}

/// What one item's access rule says about the binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "verdict", content = "reason", rename_all = "snake_case")]
pub enum AclVerdict {
    /// A decrypt entry trusts the binary's path: no prompt expected.
    NamesBinary,
    /// A decrypt entry trusts any application: no prompt expected.
    AnyApplication,
    /// The decrypt entries trust only other paths: a prompt is expected.
    NamesOther,
    /// No decrypt entry trusts any application: every read prompts.
    NoTrustedApps,
    /// The ACL could not be read; nothing was changed.
    CouldNotCheck(String),
}

/// One item's row: its service, account and verdict. Never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemAclRow {
    /// The Keychain service.
    pub service: String,
    /// The Keychain account.
    pub account: String,
    /// The judged access rule.
    #[serde(flatten)]
    pub verdict: AclVerdict,
}

/// The AC3 count: items with no prompt expected, with one, and unread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct AclCounts {
    /// [`AclVerdict::NamesBinary`] or [`AclVerdict::AnyApplication`].
    pub matching: usize,
    /// [`AclVerdict::NamesOther`] or [`AclVerdict::NoTrustedApps`].
    pub not_matching: usize,
    /// [`AclVerdict::CouldNotCheck`].
    pub could_not_check: usize,
}

/// Whether the run as a whole produced rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", content = "reason", rename_all = "snake_case")]
pub enum AclOutcome {
    /// Every item was listed; each row carries its own verdict.
    Checked,
    /// The item list could not be read; nothing was changed.
    CouldNotCheck(String),
    /// This platform has no Keychain ACLs to read.
    Unsupported,
}

/// The stored-ACL check's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AclReport {
    /// The binary path the ACLs were compared with.
    pub binary: PathBuf,
    /// Whether the run produced rows.
    #[serde(flatten)]
    pub outcome: AclOutcome,
    /// The AC3 count over `items`.
    pub counts: AclCounts,
    /// One row per trusty-secrets item, in the source's order.
    pub items: Vec<ItemAclRow>,
}

/// The fix an operator runs for a non-matching item (#12479 AC3).
pub const FIX_COMMAND: &str = "tm secrets migrate";

/// Whether `service` is one trusty-secrets writes: the vault blob, its
/// backups, a control item (`trusty-secrets.*`) or a per-item value
/// (`trusty/<owner>/<repo>`).
pub(crate) fn is_trusty_service(service: &str) -> bool {
    service.starts_with("trusty-secrets.") || service.starts_with("trusty/")
}

/// Judge one item's ACL entries against `binary`, any of whose spellings
/// (as given, canonical) counts.
///
/// Why: the decision is the part a test must pin without a Keychain.
/// What: only entries authorizing decrypt count. Any of them trusting any
/// application is [`AclVerdict::AnyApplication`]; any naming a `binary`
/// path is [`AclVerdict::NamesBinary`]; one naming another path is
/// [`AclVerdict::NamesOther`]; otherwise [`AclVerdict::NoTrustedApps`].
/// #12479 (ruling Dpe): a path comparison only, never code-signing identity.
/// Test: `judge_names_binary_when_a_decrypt_entry_trusts_its_path`,
/// `judge_names_other_when_only_another_path_is_trusted`,
/// `judge_no_trusted_apps_when_the_list_is_empty`,
/// `judge_any_application_when_the_list_is_absent`.
pub(crate) fn judge(entries: &[AclEntry], binary: &[PathBuf]) -> AclVerdict {
    let decrypt: Vec<&AclEntry> = entries.iter().filter(|e| e.decrypt).collect();
    if decrypt.iter().any(|e| e.apps.is_none()) {
        return AclVerdict::AnyApplication;
    }
    let apps = decrypt.iter().filter_map(|e| e.apps.as_ref()).flatten();
    let mut any_app = false;
    for app in apps {
        if binary.iter().any(|b| b == app) {
            return AclVerdict::NamesBinary;
        }
        any_app = true;
    }
    if any_app {
        AclVerdict::NamesOther
    } else {
        AclVerdict::NoTrustedApps
    }
}

/// `binary` as given and, when it resolves, its canonical path.
fn spellings(binary: &Path) -> Vec<PathBuf> {
    let mut out = vec![binary.to_path_buf()];
    if let Ok(real) = std::fs::canonicalize(binary)
        && real != binary
    {
        out.push(real);
    }
    out
}

/// Run the stored-ACL check over `source` for `binary`.
///
/// Why: AC1's stored-ACL check and AC3's count, from one read-only pass.
/// What: lists the items, keeps the trusty-secrets ones, judges each. A
/// list error is [`AclOutcome::CouldNotCheck`] with no rows; an item's ACL
/// error is that item's [`AclVerdict::CouldNotCheck`]. Never writes.
/// Test: `check_counts_each_verdict_and_skips_other_services`,
/// `check_reports_an_item_error_as_could_not_check_and_acts_on_nothing`,
/// `check_reports_a_list_error_as_could_not_check_overall`.
pub(crate) fn check(source: &dyn AclSource, binary: &Path) -> AclReport {
    let mut report = AclReport {
        binary: binary.to_path_buf(),
        outcome: AclOutcome::Checked,
        counts: AclCounts::default(),
        items: Vec::new(),
    };
    let ids = match source.items() {
        Ok(ids) => ids,
        Err(reason) => {
            report.outcome = AclOutcome::CouldNotCheck(reason);
            return report;
        }
    };
    let binary = spellings(binary);
    for id in ids.into_iter().filter(|id| is_trusty_service(&id.service)) {
        let verdict = match source.acls(&id) {
            Ok(entries) => judge(&entries, &binary),
            Err(reason) => AclVerdict::CouldNotCheck(reason),
        };
        match verdict {
            AclVerdict::NamesBinary | AclVerdict::AnyApplication => report.counts.matching += 1,
            AclVerdict::NamesOther | AclVerdict::NoTrustedApps => report.counts.not_matching += 1,
            AclVerdict::CouldNotCheck(_) => report.counts.could_not_check += 1,
        }
        report.items.push(ItemAclRow {
            service: id.service,
            account: id.account,
            verdict,
        });
    }
    report
}

/// Check every trusty-secrets item in `keychain` (the default keychain when
/// `None`) against `binary`.
///
/// Why: the entry point the `trusty-secrets acl-check` verb, and through it
/// an installer or status line, reads (#12479 AC1, AC3).
/// What: macOS reads ACLs through the public Security framework calls in
/// `acl_os`; a keychain that is locked or will not open is
/// [`AclOutcome::CouldNotCheck`]. Read-only, never prompts by design.
/// #12479 (ruling Dpe): paths only, not code-signing identity.
/// Test: `check_reports_a_list_error_as_could_not_check_overall` (the
/// logic); the OS read is the throwaway-keychain live check in #12479.
#[cfg(target_os = "macos")]
pub fn check_stored_acls(binary: &Path, keychain: Option<&Path>) -> AclReport {
    match super::acl_os::OsAclSource::open(keychain) {
        Ok(source) => check(&source, binary),
        Err(reason) => check(&Unreadable(reason), binary),
    }
}

/// Off macOS there are no Keychain ACLs: [`AclOutcome::Unsupported`].
#[cfg(not(target_os = "macos"))]
pub fn check_stored_acls(binary: &Path, _keychain: Option<&Path>) -> AclReport {
    AclReport {
        binary: binary.to_path_buf(),
        outcome: AclOutcome::Unsupported,
        counts: AclCounts::default(),
        items: Vec::new(),
    }
}

/// A source whose keychain did not open: every call is that error.
#[cfg(target_os = "macos")]
struct Unreadable(String);

#[cfg(target_os = "macos")]
impl AclSource for Unreadable {
    fn items(&self) -> Result<Vec<ItemId>, String> {
        Err(self.0.clone())
    }
    fn acls(&self, _id: &ItemId) -> Result<Vec<AclEntry>, String> {
        Err(self.0.clone())
    }
}

#[cfg(test)]
#[path = "acl_check_tests.rs"]
mod tests;
