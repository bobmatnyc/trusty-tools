//! The per-store outcome a mirrored `secrets.set` reports (#14103).
//!
//! Why: with `mirror_onepassword` on, one `set` touches the Keychain and
//! 1Password, and either can save, keep, refuse or fail on its own. One
//! `New|Updated` outcome cannot say which; the caller needs one row per
//! store (design `docs/research/secrets-dual-store/design.md` §2.4).
//! What: [`StoreOutcome`] and [`BackendResult`], carried in
//! [`super::SetResponse::backends`]. A `reason` is a fixed code from
//! [`reason`], never `op` stderr and never a value.
//! Test: `dual_set_row_table_writes_exactly_what_the_design_says`,
//! `api_set_response_without_backends_still_decodes`.

use serde::{Deserialize, Serialize};

use super::BackendId;

/// What one store did with a mirrored `set`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StoreOutcome {
    /// The store had no copy; one was created.
    Saved,
    /// The store's copy was replaced.
    Updated,
    /// The store already held the requested value; nothing was written.
    ExistsSame,
    /// The store's copy disagrees; nothing was written to it.
    Conflict,
    /// The store could not be read or written; `reason` says why.
    Failed,
    /// Not attempted, because the other store stopped the call.
    Skipped,
}

/// One store's row in [`super::SetResponse::backends`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BackendResult {
    /// The store, e.g. `keychain` or `onepassword`.
    pub backend: BackendId,
    /// What it did.
    pub outcome: StoreOutcome,
    /// A [`reason`] code for `conflict` and `failed`, and
    /// [`reason::INDEX_FAILED`] for a `saved` or `updated` store; else `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl BackendResult {
    /// A row for `backend` with `outcome` and no reason.
    pub fn new(backend: BackendId, outcome: StoreOutcome) -> Self {
        Self {
            backend,
            outcome,
            reason: None,
        }
    }

    /// This row with the reason code `code`.
    #[must_use]
    pub fn because(mut self, code: &str) -> Self {
        self.reason = Some(code.to_string());
        self
    }
}

/// The reason codes a [`BackendResult`] carries.
pub mod reason {
    /// The copies disagree; the owner reconciles them by hand.
    pub const RECONCILIATION_NEEDED: &str = "reconciliation_needed";
    /// The store is locked or signed out.
    pub const LOCKED: &str = "locked";
    /// The call ran past its time cap.
    pub const TIMEOUT: &str = "timeout";
    /// 1Password has no vault with the trusty vault's name.
    pub const NO_VAULT: &str = "no_vault";
    /// More than one item has the key's title.
    pub const AMBIGUOUS: &str = "ambiguous";
    /// An item with the key's title is not a Password item.
    pub const FOREIGN_CATEGORY: &str = "foreign_category";
    /// The store's CLI is not installed where the server looks.
    pub const NOT_INSTALLED: &str = "not_installed";
    /// The store is not enabled or not in this build.
    pub const UNAVAILABLE: &str = "unavailable";
    /// The store holds the new value, but its index row was not written.
    pub const INDEX_FAILED: &str = "index_failed";
    /// Any other failure.
    pub const BACKEND_FAILED: &str = "backend_failed";
}
