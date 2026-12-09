//! Project registry: models, on-disk persistence, lifecycle management, and
//! NL-to-project resolver (WI-5, #1517).
//!
//! Why: the project registry tracks known repositories so operators and driver
//! skills can reference projects by name rather than supplying a full URL on
//! every session spawn. It seeds from `config.yaml`, auto-registers projects
//! from session history at boot, exposes typed MCP tools, and now provides a
//! natural-language resolver that maps free-text queries to registered projects.
//! What: re-exports [`Project`], [`ProjectRegistry`], [`derive_name_from_url`],
//! and the error types from the four submodules:
//! - `record` — the [`Project`] struct and `derive_name_from_url`.
//! - `store`  — [`ProjectStore`] on-disk JSON persistence.
//! - `registry` — [`ProjectRegistry`] lifecycle manager.
//! - `resolver` — NL→project resolver, session↔project binding, fleet grouping.
//! - `session_registration` — a session start's own checkout row, and the
//!   `owner/repo` → checkout lookup `tm secrets assign` uses (#10368).
//! - `worktree_adoption` — adopting a project's PRE-EXISTING worktrees at
//!   registration time (#7357), so a repo that had agent activity before it was
//!   registered is still surveyed and reclaimable.
//! - `worktree_policy` — the `worktree` opt-out decision, shared by the daemon
//!   and the out-of-process `tm` CLI (#3455, #4300). Since #5207 a project's
//!   own committed `.trusty-mpm.toml` outranks the machine-global registry;
//!   see [`worktree_enabled_for_project`]. The separate `agent_worktree` key
//!   (#5814) answers a different question — whether a DISPATCHED AGENT gets a
//!   worktree — through [`dispatched_agent_worktree_enabled`].
//! Test: each submodule carries inline unit tests; run with
//! `cargo test -p trusty-mpm`.
//!
//! [`Project`]: crate::project::Project
//! [`ProjectRegistry`]: crate::project::ProjectRegistry
//! [`derive_name_from_url`]: crate::project::derive_name_from_url
//! [`ProjectStore`]: crate::project::store::ProjectStore
//! [`worktree_enabled_for_project`]: crate::project::worktree_enabled_for_project
//! [`dispatched_agent_worktree_enabled`]: crate::project::dispatched_agent_worktree_enabled

pub mod project_key;
pub mod record;
pub mod registry;
pub mod resolver;
// #10368: a session start registers its own checkout.
pub mod session_registration;
pub mod store;
pub mod worktree_adoption;
pub mod worktree_policy;
// #10592: ledger-only removal of adopted worktrees.
pub mod worktree_unadopt;

pub use project_key::{
    accepted_index_ids_for, assign_project_key, index_id_for_registered_root, index_id_for_root_in,
    project_key_from_repo_url, registered_project_for_root, registered_project_for_root_in,
};
pub use record::{Project, RegistrationSource, derive_name_from_url};
pub use registry::ProjectRegistry;
pub use resolver::{
    DISAMBIGUATION_FLOOR, KEYWORD_COLLECTION_FLOOR, ProjectFleet, ProjectMatch, ProjectResolution,
    ResolutionReason, ResolverError, fleet_by_project, local_checkout_for, local_checkout_for_url,
    one_project_per_repo, resolve_project, resolve_session_project,
};
pub use session_registration::{
    CheckoutLookupError, SessionRegistration, SessionRegistrationError, register_session_checkout,
    register_session_checkout_in, registered_checkout,
};
pub use store::ProjectStoreError;
pub use worktree_adoption::{
    AdoptedWorktree, AdoptionStore, BackfillReport, RecordOutcome, SkipReason, UnrecordedWorktree,
    adopted_anchors, adopted_anchors_under, backfill_checkout, default_adopted_anchors,
    project_owning_checkout,
};
pub use worktree_policy::{
    dispatched_agent_worktree_enabled, registry_data_dir, registry_data_dir_under,
    try_registry_data_dir, worktree_enabled_for_origin, worktree_enabled_for_origin_at,
    worktree_enabled_for_project, worktree_enabled_in, worktree_override_in_project,
};
pub use worktree_unadopt::{UnadoptReport, unadopt_paths};
