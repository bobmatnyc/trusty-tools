//! The `store` feature: backends, the names-only index, scopes, masking, and
//! config resolution (DOC-74 §15.2).
//!
//! Why: this is the half of the crate that touches the OS — the keychain,
//! the value files, the index directory, the git remote — so callers that
//! only name keys can leave it out.
//! What: re-exports of the submodules below, including [`resolve`], the
//! in-process `secret://` resolver behind `tm secrets exec`. Every OS
//! touchpoint sits in the private `platform` module.
//! Test: the `*_tests.rs` files beside this module.

// #12479: whether each stored item's ACL still names this binary (read-only).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub mod acl_check;
// #12479: the macOS ACL reader behind `acl_check`; public Security calls only.
#[cfg(target_os = "macos")]
mod acl_os;
pub mod agent_deny;
mod backend;
// #10524: the Keychain backend's calls over the one vault blob item.
mod blob_keychain;
// #10524: `secrets.migrate` — per-item Keychain items into the blob and back.
#[cfg_attr(not(feature = "server"), allow(dead_code))]
pub(crate) mod blob_migrate;
// #12590: bounded migrate reads and write lock, and the step that stopped.
#[cfg_attr(not(feature = "server"), allow(dead_code))]
pub(crate) mod migrate_bounds;
// #12479: re-pin an owned item's ACL by delete + add, restoring on failure.
#[cfg_attr(not(feature = "server"), allow(dead_code))]
pub(crate) mod blob_repin;
// #12479: whether this binary's new Keychain items trust a stable requirement.
#[cfg_attr(not(feature = "server"), allow(dead_code))]
pub(crate) mod caller_signing;
// #7520: the server's per-session cache of CLI-backed values; only the
// server builds one, so without `server` it is never constructed.
#[cfg_attr(
    not(feature = "server"),
    allow(dead_code, reason = "only the server's `State` builds a cache")
)]
mod cache;
// #10524: the unlock grant's values, in locked pages; server only.
#[cfg_attr(
    not(feature = "server"),
    allow(dead_code, reason = "only the server's `State` opens a grant")
)]
pub(crate) mod grant_cache;
#[cfg_attr(not(feature = "server"), allow(dead_code))]
mod locked;
// #10524: the Keychain backend answered from the grant's held blob.
#[cfg_attr(not(feature = "server"), allow(dead_code))]
mod held_keychain;
// #7524 P2-M1: the per-request deadline the server sets and the runner reads.
#[cfg(any(feature = "server", feature = "cli-backends"))]
pub(crate) mod deadline;
// #14103: the Keychain + 1Password managed dual write.
#[cfg(feature = "server")]
pub(crate) mod dual_set;
#[cfg(all(test, feature = "server"))]
mod dual_set_tests;
// #14103: one mirrored set at a time per key.
#[cfg(feature = "server")]
pub(crate) mod key_locks;
// #7519: the runner the CLI-backed backends share; Unix only, because it
// kills the child's process group.
#[cfg(all(unix, feature = "cli-backends"))]
pub mod cli;
pub mod config;
mod dotenv;
// #9069: the GitHub Actions sync target; spawns `gh` through `cli`.
#[cfg(all(unix, feature = "cli-backends"))]
pub mod github_actions;
// #9069 PR 2: the Vercel sync target; spawns `vercel` through `cli`.
#[cfg(all(unix, feature = "cli-backends"))]
pub mod vercel;
// #9326: the 0600 value-file backend needs Unix modes and owners. #4567: the
// audit sink reuses its mode, owner and symlink checks, so it is crate-visible.
#[cfg(unix)]
pub(crate) mod file;
#[cfg(unix)]
mod file_controls;
mod index;
// #7519 P3: the Keeper Commander backend; spawns `keeper` through `cli`.
#[cfg(all(unix, feature = "cli-backends"))]
pub mod keeper;
mod keychain;
// #11429: the index row a `set` abandoned at the time limit still owes.
pub(crate) mod late_write;
// #10998: a named copy's read of any Keychain item; only the server copies.
#[cfg(feature = "server")]
pub(crate) mod keychain_item;
#[cfg(any(test, feature = "test-support"))]
mod memory;
// #10524: the in-memory item store every blob test uses.
#[cfg(test)]
pub(crate) mod mem_items;
// #7519: the 1Password backend; spawns `op` through `cli`.
#[cfg(all(unix, feature = "cli-backends"))]
pub mod onepassword;
pub(crate) mod platform;
// #7519 P4: the absolute-PATH program lookup; the CLI backends and doctor's
// tool detection share it, so it is not behind `cli-backends` alone.
#[cfg(all(unix, any(feature = "server", feature = "cli-backends")))]
pub(crate) mod program;
pub mod resolve;
mod scope;
mod secret_store;
mod set_undo;
// #7524 P2-L7: the time limit on every Keychain call. #11215: crate-visible
// so the server's tests wrap a fake hung backend in it.
pub(crate) mod time_limit;
// #11215: the last time-out's wait, read by the server's reply and audit row.
pub(crate) mod timeout_note;
// #10524: every trusty Keychain item in one Keychain item.
pub(crate) mod vault_blob;

pub use agent_deny::{
    AgentDenyMigration, ControlItem, DEFAULT_AGENT_DENY_MIGRATION, DenyAudit, is_push_only,
};
#[cfg(test)]
pub(crate) use blob_keychain::BlobKeychain;
#[cfg(feature = "server")]
pub(crate) use held_keychain::HeldKeychain;
// #7524: only the server's `State` reads it; unused without `server`.
#[cfg(feature = "server")]
pub(crate) use backend::KEYCHAIN_COMPILED;
// #7524 P2-M2: the server's factory names the 1Password directories itself.
#[cfg(feature = "server")]
pub(crate) use backend::open_backend_at_in;
// #9069: doctor's sync-target rows, judged without a destination or a spawn.
#[cfg(feature = "server")]
pub(crate) use backend::sync_target_ready;
pub use backend::{
    Capabilities, SecretBackend, cli_backends, default_backend, local_backends, open_backend,
    open_backend_at, open_sync_target_at, swept_backends, sync_targets,
};
pub(crate) use cache::{OpenedUnder, SecretCache};
pub use dotenv::parse_dotenv;
#[cfg(unix)]
pub use file::{FileBackend, VALUES_SUBDIR};
pub use index::{DEFAULT_LOCK_TIMEOUT, INDEX_SUBDIR, NamesIndex};
pub use keychain::{KEYCHAIN_CALL_TIMEOUT, KeychainBackend};
// #11786: doctor reads an existing control item under the probe's bound.
#[cfg(feature = "server")]
pub(crate) use keychain::{DENY_MIGRATED_SERVICE, KEYCHAIN_PROBE_TIMEOUT};
// #9066: `mask_secret` moved to `api` for the console bridge; same path here.
pub use crate::api::{MASK_HEAD_CHARS, mask_length_only, mask_secret};
#[cfg(any(test, feature = "test-support"))]
pub use memory::MemoryBackend;
pub use platform::{GIT_ENV_REDIRECTS, git_redirect_vars};
pub use resolve::{EnvEntry, ResolvedVar, VarSource, resolve_env, resolve_reference};
pub use scope::{
    RemoteIdentity, RemoteRefusal, SUPPORTED_REMOTE_HOST, ScopeSet, VaultOverride,
    parse_remote_identity,
};
pub use secret_store::SecretStore;
// #14103: how a mirrored set judges its caller.
#[cfg(feature = "server")]
pub(crate) use secret_store::Writer as StoreWriter;
// #11738: named on an audit record when a read fell back from a corrupt blob.
pub use vault_blob::BlobFallback;

#[cfg(test)]
#[path = "config_scope_tests.rs"]
mod config_scope_tests;
#[cfg(test)]
#[path = "index_tests.rs"]
mod index_tests;
#[cfg(test)]
#[path = "resolve_tests.rs"]
mod resolve_tests;
#[cfg(test)]
#[path = "store_tests.rs"]
mod store_tests;
