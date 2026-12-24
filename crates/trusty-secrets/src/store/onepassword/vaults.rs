//! Vault organization against 1Password: the read-only preview and the
//! scoped create (#14103, design §2.9 and §2.9.1).
//!
//! Why: the owner asked to synchronize vault organization. A trusty vault
//! `trusty/<owner>[/<repo>]` is also the name of its 1Password vault, and a
//! `set` into a missing one fails `no_vault`. The preview says which exist;
//! the apply creates only selected missing ones, and only when a fresh
//! preview still matches the one the owner looked at.
//! What: [`OnePasswordBackend::preview`] runs `op vault list --format json`
//! and, per exactly-matched vault, `op item list --vault <id> --format
//! json`; it counts items and compares titles with the indexed keys, never
//! reading a value. [`OnePasswordBackend::apply`] re-runs the preview,
//! aborts before any create on any stop reason, then runs `op vault create
//! <name>` per selected row with a fresh `op vault list` after each. No
//! other `op` command is reachable from here: no rename, delete, grant,
//! edit or read.
//! Test: `vaults_tests.rs` beside this file.

use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::OnePasswordBackend;
use super::item::{self, Listed};
use crate::api::methods::{
    ApplyResult, VaultApplyRequest, VaultApplyResponse, VaultApplyRow, VaultPreviewResponse,
    VaultRow, VaultStatus, vault_reason as code,
};
use crate::api::{BackendId, SecretKey, SecretsError, VaultName};
use crate::store::cli::Verdict;

/// The 1Password vault type of the account-wide shared vault.
// #14103: whether `op vault list` marks other shared vaults is live step V2.
const SHARED_TYPE: &str = "EVERYONE";

/// One `op vault list --format json` row: id, name and type only.
#[derive(Debug, Deserialize)]
struct ListedVault {
    id: String,
    name: String,
    #[serde(default, rename = "type")]
    kind: Option<String>,
}

/// A preview row with the 1Password ids it matched, which feed the
/// `preview_id` but never reach the wire.
struct Previewed {
    row: VaultRow,
    matched: Vec<String>,
}

/// `name` folded for the `name_variant` comparison: lowercase, no whitespace.
fn folded(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The rows of `items` titled `key`.
fn titled<'a>(items: &'a [Listed], key: &'a SecretKey) -> impl Iterator<Item = &'a Listed> + 'a {
    items.iter().filter(move |i| i.title == key.as_str())
}

fn status_str(status: VaultStatus) -> &'static str {
    match status {
        VaultStatus::Present => "present",
        VaultStatus::Missing => "missing",
        VaultStatus::Ambiguous => "ambiguous",
        _ => "unknown",
    }
}

fn row(vault: &VaultName, status: VaultStatus, count: usize, reason: Option<&str>) -> VaultRow {
    VaultRow {
        vault: vault.clone(),
        status,
        item_count: count,
        reason_code: reason.map(str::to_string),
    }
}

impl OnePasswordBackend {
    /// `op vault list --format json`, parsed; any failure is `Err`.
    ///
    /// What: only a well-formed JSON array is a listing; `[]` is zero
    /// vaults. Empty or whitespace output, malformed JSON, or any other JSON
    /// value is `Err`, so the preview says `unknown` and the apply stops.
    /// Test: `vault_preview_of_empty_or_malformed_vault_list_output_is_unknown`,
    /// `vault_apply_on_empty_vault_list_output_creates_nothing`.
    fn vault_list(&self) -> Result<Vec<ListedVault>, SecretsError> {
        let run = self
            .untargeted()?
            .args(["vault", "list", "--format", "json"])
            .run()?;
        if run.verdict != Verdict::Ok {
            return Err(self.vault_failed("the 1Password vault list could not be read"));
        }
        // #14103: empty output is not "no vaults"; it fails the parse below.
        serde_json::from_str(run.stdout.expose())
            .map_err(|_| self.vault_failed("the CLI's vault list did not parse"))
    }

    /// `op item list --vault <id> --format json`: titles and categories.
    ///
    /// What: output that is not a JSON array is `Err`, so the row is
    /// `unknown` (#14103).
    /// Test: `vault_preview_of_a_blank_or_malformed_item_list_is_unknown`.
    fn vault_items(&self, vault_id: &str) -> Result<Vec<Listed>, SecretsError> {
        let id = item::checked_id(vault_id).map_err(|reason| self.vault_failed(reason))?;
        let run = self
            .untargeted()?
            .args(["item", "list", "--vault", id, "--format", "json"])
            .run()?;
        if run.verdict != Verdict::Ok {
            return Err(self.vault_failed("the 1Password item list could not be read"));
        }
        item::listing(run.stdout.expose()).map_err(|reason| self.vault_failed(reason))
    }

    /// `op vault create <name>`: the validated name only, no optional flag.
    fn vault_create(&self, name: &VaultName) -> Result<(), SecretsError> {
        let run = self
            .untargeted()?
            .args(["vault", "create", name.as_str()])
            .run()?;
        match run.verdict {
            Verdict::Ok => Ok(()),
            _ => Err(self.vault_failed("the 1Password vault could not be created")),
        }
    }

    fn vault_failed(&self, reason: &'static str) -> SecretsError {
        SecretsError::Backend {
            backend: BackendId::ONEPASSWORD.to_string(),
            vault: "(none)".to_string(),
            key: "(none)".to_string(),
            reason: reason.to_string(),
        }
    }

    /// One trusty vault against the account's `listed` vaults.
    fn classify(&self, vault: &VaultName, keys: &[SecretKey], listed: &[ListedVault]) -> Previewed {
        let exact: Vec<&ListedVault> = listed.iter().filter(|v| v.name == vault.as_str()).collect();
        let variants: Vec<&ListedVault> = listed
            .iter()
            .filter(|v| v.name != vault.as_str() && folded(&v.name) == folded(vault.as_str()))
            .collect();
        let mut matched: Vec<String> = exact
            .iter()
            .chain(&variants)
            .map(|v| v.id.clone())
            .collect();
        matched.sort();
        let ambiguous = |reason| row(vault, VaultStatus::Ambiguous, 0, Some(reason));
        let found = match (exact.as_slice(), variants.is_empty()) {
            ([], true) => row(vault, VaultStatus::Missing, 0, None),
            ([], false) | ([_], false) => ambiguous(code::NAME_VARIANT),
            ([only], true) if only.kind.as_deref() == Some(SHARED_TYPE) => {
                ambiguous(code::SHARED_VAULT)
            }
            ([only], true) => match self.vault_items(&only.id) {
                Err(_) => row(vault, VaultStatus::Unknown, 0, Some(code::ACCESS_UNCLEAR)),
                Ok(items) => {
                    let reason = if keys.iter().any(|k| titled(&items, k).count() > 1) {
                        Some(code::TITLE_COLLISION)
                    } else if keys
                        .iter()
                        .any(|k| titled(&items, k).any(|i| i.category != item::CATEGORY))
                    {
                        Some(code::FOREIGN_CATEGORY)
                    } else {
                        None
                    };
                    let status = match reason {
                        Some(_) => VaultStatus::Ambiguous,
                        None => VaultStatus::Present,
                    };
                    row(vault, status, items.len(), reason)
                }
            },
            _ => ambiguous(code::SEVERAL_VAULTS),
        };
        Previewed {
            row: found,
            matched,
        }
    }

    /// The design §2.9 preview of `vaults`, each with its indexed keys.
    ///
    /// Why: names, counts and codes are what the owner decides on; no item
    /// title or value leaves this function.
    /// What: one `op vault list`; a failure there, or output that is not a
    /// JSON array, makes every row `unknown` (`access_unclear`), never
    /// `missing`. Then one `op item list` per
    /// vault with exactly one private exact match. `preview_id` is the hex
    /// SHA-256 over `scope`, the pinned account, and every row's name,
    /// status, reason, count and matched vault ids.
    /// Test: `vault_preview_reports_each_status_and_reason`,
    /// `vault_preview_of_a_locked_op_is_unknown_never_missing`,
    /// `vault_preview_of_empty_or_malformed_vault_list_output_is_unknown`,
    /// `vault_preview_runs_only_list_calls`.
    pub(crate) fn preview(
        &self,
        scope: &str,
        vaults: &[(VaultName, Vec<SecretKey>)],
    ) -> VaultPreviewResponse {
        let previewed: Vec<Previewed> = match self.vault_list() {
            Ok(listed) => vaults
                .iter()
                .map(|(vault, keys)| self.classify(vault, keys, &listed))
                .collect(),
            Err(_) => vaults
                .iter()
                .map(|(vault, _)| Previewed {
                    row: row(vault, VaultStatus::Unknown, 0, Some(code::ACCESS_UNCLEAR)),
                    matched: Vec::new(),
                })
                .collect(),
        };
        let mut hash = Sha256::new();
        let account = self.settings.account.as_deref().unwrap_or("");
        hash.update(format!("scope={scope}\naccount={account}\n"));
        for p in &previewed {
            let r = &p.row;
            hash.update(format!(
                "{}\t{}\t{}\t{}\t{}\n",
                r.vault,
                status_str(r.status),
                r.reason_code.as_deref().unwrap_or(""),
                r.item_count,
                p.matched.join(",")
            ));
        }
        let preview_id = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        VaultPreviewResponse {
            preview_id,
            rows: previewed.into_iter().map(|p| p.row).collect(),
        }
    }

    /// The design §2.9.1 scoped create of `request.vaults`.
    ///
    /// Why: a create the owner did not select, or one decided on a preview
    /// that is no longer true, could make a vault next to one that appeared
    /// meanwhile; so every row is re-checked against a fresh preview first.
    /// What: re-runs [`Self::preview`]. A different `preview_id` is
    /// `stale_preview` for every row; a name not in it `not_in_preview`; a
    /// row not `missing` `not_missing` (`access_unclear` when `unknown`, its
    /// own code when `ambiguous`); no pinned account `access_unclear`. Any
    /// stop reason aborts before the first create: every row is
    /// `not_created`. Otherwise one `op vault create <name>` per row in
    /// order, each followed by `op vault list`, which must show exactly one
    /// exact match (else `unverified`). A failed create or check ends the
    /// apply; later rows are `not_attempted`; nothing is rolled back.
    /// Test: `vault_apply_creates_only_the_selected_missing_rows`,
    /// `vault_apply_stops_before_any_create_on_each_stop_reason`,
    /// `vault_apply_create_failure_mid_list_reports_created_rows_and_stops`.
    pub(crate) fn apply(
        &self,
        scope: &str,
        vaults: &[(VaultName, Vec<SecretKey>)],
        request: &VaultApplyRequest,
    ) -> VaultApplyResponse {
        let fresh = self.preview(scope, vaults);
        let pinned = self.settings.account.is_some();
        let reasons: Vec<Option<String>> = request
            .vaults
            .iter()
            .map(|name| {
                if fresh.preview_id != request.preview_id {
                    return Some(code::STALE_PREVIEW.to_string());
                }
                let Some(found) = fresh.rows.iter().find(|r| &r.vault == name) else {
                    return Some(code::NOT_IN_PREVIEW.to_string());
                };
                match found.status {
                    VaultStatus::Missing if pinned => None,
                    VaultStatus::Missing | VaultStatus::Unknown => {
                        Some(code::ACCESS_UNCLEAR.to_string())
                    }
                    VaultStatus::Ambiguous => found.reason_code.clone(),
                    _ => Some(code::NOT_MISSING.to_string()),
                }
            })
            .collect();
        let outcome = |vault: &VaultName, result, reason: Option<&str>| VaultApplyRow {
            vault: vault.clone(),
            result,
            reason: reason.map(str::to_string),
        };
        // #14103: step 3 — any stop reason aborts before the first create.
        if reasons.iter().any(Option::is_some) {
            let rows = request
                .vaults
                .iter()
                .zip(&reasons)
                .map(|(v, r)| outcome(v, ApplyResult::NotCreated, r.as_deref()))
                .collect();
            return VaultApplyResponse {
                preview_id: fresh.preview_id,
                rows,
            };
        }
        let mut rows = Vec::with_capacity(request.vaults.len());
        let mut stopped = false;
        for vault in &request.vaults {
            if stopped {
                rows.push(outcome(vault, ApplyResult::NotAttempted, None));
                continue;
            }
            let (result, reason) = match self.vault_create(vault) {
                Err(_) => (ApplyResult::Failed, Some(code::CREATE_FAILED)),
                Ok(()) => match self.vault_list() {
                    Ok(listed)
                        if listed.iter().filter(|v| v.name == vault.as_str()).count() == 1 =>
                    {
                        (ApplyResult::Created, None)
                    }
                    _ => (ApplyResult::Unverified, Some(code::UNVERIFIED)),
                },
            };
            stopped = result != ApplyResult::Created;
            rows.push(outcome(vault, result, reason));
        }
        VaultApplyResponse {
            preview_id: fresh.preview_id,
            rows,
        }
    }
}
