//! `secrets.vault_preview` and `secrets.vault_apply` request and response
//! types (#14103, design §2.9).
//!
//! Why: the owner asked to synchronize vault organization between trusty
//! and 1Password. The preview lists, per trusty vault in scope, whether
//! 1Password has a matching vault; the apply creates only the missing rows
//! the caller selected from one preview.
//! What: [`VaultScope`], the preview's [`VaultPreviewRequest`] /
//! [`VaultPreviewResponse`] of [`VaultRow`]s, and the apply's
//! [`VaultApplyRequest`] / [`VaultApplyResponse`] of [`VaultApplyRow`]s.
//! Names, counts and fixed codes only; no item title and no value.
//! Test: `vault_preview_reports_each_status_and_reason`,
//! `vault_apply_creates_only_the_selected_missing_rows`.

use serde::{Deserialize, Serialize};

use super::VaultName;

/// Which of the checkout's trusty vaults a preview covers.
///
/// What: `project` is `trusty/<owner>/<repo>`, `group` the owner vault
/// `trusty/<owner>`. A request naming neither covers both. Every vault is
/// derived from the checkout, never named by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum VaultScope {
    /// The checkout's project vault.
    Project,
    /// The checkout's owner vault.
    Group,
}

/// `secrets.vault_preview` request, beside `project`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct VaultPreviewRequest {
    /// The vaults covered; `None` is the project and the owner vault.
    #[serde(default)]
    pub scope: Option<VaultScope>,
}

impl VaultPreviewRequest {
    /// A preview of `scope`.
    pub fn new(scope: Option<VaultScope>) -> Self {
        Self { scope }
    }
}

/// Whether 1Password has a vault for one trusty vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum VaultStatus {
    /// Exactly one private vault has the exact name.
    Present,
    /// No vault has the name or a variant of it.
    Missing,
    /// A match exists but is not safe to use; `reason_code` says why.
    Ambiguous,
    /// `op` was locked, timed out, or answered something unreadable.
    Unknown,
}

/// One preview row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VaultRow {
    /// The trusty vault, which is also the 1Password vault name.
    pub vault: VaultName,
    /// What 1Password has.
    pub status: VaultStatus,
    /// Items in the matched vault; `0` unless `present` or `ambiguous`.
    pub item_count: usize,
    /// A fixed code for `ambiguous` and `unknown`; `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

/// `secrets.vault_preview` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VaultPreviewResponse {
    /// SHA-256 (hex) over the scope, the pinned account and every row.
    pub preview_id: String,
    /// One row per trusty vault in scope.
    pub rows: Vec<VaultRow>,
}

/// `secrets.vault_apply` request, beside `project`.
///
/// What: `preview_id` from a preview of the same `scope`, the `vaults` to
/// create (each a row of that preview), and `confirm: true`. There is no
/// "all" and no default selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct VaultApplyRequest {
    /// The scope the preview covered.
    #[serde(default)]
    pub scope: Option<VaultScope>,
    /// The preview's `preview_id`.
    pub preview_id: String,
    /// The rows to create.
    pub vaults: Vec<VaultName>,
    /// Must be `true`.
    #[serde(default)]
    pub confirm: bool,
}

impl VaultApplyRequest {
    /// A confirmed apply of `vaults` from the preview `preview_id`.
    pub fn new(scope: Option<VaultScope>, preview_id: String, vaults: Vec<VaultName>) -> Self {
        Self {
            scope,
            preview_id,
            vaults,
            confirm: true,
        }
    }
}

/// What the apply did for one selected vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ApplyResult {
    /// Created and verified by a fresh listing.
    Created,
    /// Not created: the apply stopped before any create; `reason` says why.
    NotCreated,
    /// The create failed; the apply stopped here.
    Failed,
    /// Created, but a fresh listing did not show exactly one match.
    Unverified,
    /// Not tried, because an earlier row stopped the apply.
    NotAttempted,
}

/// One selected vault's row in [`VaultApplyResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VaultApplyRow {
    /// The selected vault.
    pub vault: VaultName,
    /// What happened.
    pub result: ApplyResult,
    /// A fixed stop reason for `not_created`, `failed` and `unverified`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `secrets.vault_apply` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VaultApplyResponse {
    /// The fresh preview's id the apply compared against.
    pub preview_id: String,
    /// One row per selected vault, in request order.
    pub rows: Vec<VaultApplyRow>,
}

/// The fixed codes a preview row or an apply row carries.
pub mod vault_reason {
    /// More than one 1Password vault has the exact name.
    pub const SEVERAL_VAULTS: &str = "several_vaults";
    /// A vault differs only by case or whitespace.
    pub const NAME_VARIANT: &str = "name_variant";
    /// The only match is a shared vault.
    pub const SHARED_VAULT: &str = "shared_vault";
    /// Two items in the vault share one indexed key's title.
    pub const TITLE_COLLISION: &str = "title_collision";
    /// An item titled with an indexed key is not a Password item.
    pub const FOREIGN_CATEGORY: &str = "foreign_category";
    /// `op` was locked, timed out or unreadable, or no account is pinned.
    pub const ACCESS_UNCLEAR: &str = "access_unclear";
    /// The fresh preview's id differs from the request's.
    pub const STALE_PREVIEW: &str = "stale_preview";
    /// The selected vault is not a row of the preview.
    pub const NOT_IN_PREVIEW: &str = "not_in_preview";
    /// The selected row's status is not `missing`.
    pub const NOT_MISSING: &str = "not_missing";
    /// The create failed.
    pub const CREATE_FAILED: &str = "create_failed";
    /// A fresh listing did not show exactly one match after a create.
    pub const UNVERIFIED: &str = "unverified";
}
