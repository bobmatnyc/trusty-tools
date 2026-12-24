//! The [`SecretBackend`] trait and its capability flags (DOC-74 §15.4).
//!
//! Why: one trait covers native stores (Keychain), CLI sources (1Password,
//! Keeper), and write-only sync targets (Vercel, GitHub Actions). Capability
//! flags let [`super::SecretStore`] refuse an operation a backend cannot do —
//! reading back a sync target, for example — before calling it.
//! What: [`Capabilities`], [`SecretBackend`], [`open_backend`], which maps
//! a configured [`BackendId`] to an implementation, [`default_backend`],
//! the backend used when no config names one, and [`local_backends`] and
//! [`swept_backends`], every backend a `delete` must clear. #7519:
//! [`open_backend_at`] opens a CLI-backed backend from a given machine
//! config, for the server.
//! Test: `store_capabilities_gate_operations`, `store_open_backend_knows_keychain_and_file`,
//! `store_keychain_failure_never_falls_through_to_file`.

use std::fmt;
use std::ops::BitOr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::config::MachineSecretsConfig;
use super::{ControlItem, KeychainBackend, RemoteIdentity};
use crate::api::{BackendId, SecretKey, SecretValue, SecretsError, VaultName};

/// What a backend can do.
///
/// What: a small bit set. Combine with `|`; test with
/// [`Capabilities::contains`].
/// Test: `store_capabilities_gate_operations`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Capabilities(u8);

impl Capabilities {
    /// Can return a value to the `store` feature.
    pub const READ: Self = Self(1);
    /// Can store a value.
    pub const WRITE: Self = Self(1 << 1);
    /// Can list key names without reading values.
    pub const LIST_NAMES: Self = Self(1 << 2);
    /// Write-only destination; never read back.
    pub const SYNC_TARGET: Self = Self(1 << 3);

    const NAMES: [(Self, &'static str); 4] = [
        (Self::READ, "READ"),
        (Self::WRITE, "WRITE"),
        (Self::LIST_NAMES, "LIST_NAMES"),
        (Self::SYNC_TARGET, "SYNC_TARGET"),
    ];

    /// No capabilities.
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Whether every flag in `other` is set here.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Capabilities {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl fmt::Debug for Capabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let set: Vec<&str> = Self::NAMES
            .iter()
            .filter(|(flag, _)| self.contains(*flag))
            .map(|(_, name)| *name)
            .collect();
        write!(f, "Capabilities({})", set.join(" | "))
    }
}

/// A place secret values live.
///
/// Why: see the module docs.
/// What: value operations addressed by vault and key. Contract for every
/// implementation:
/// - A miss is `Ok(None)` from `get` and `Ok(false)` from `delete`. Any other
///   failure is an `Err` — never folded into a miss.
/// - No error, log line, or `Debug` output carries a value.
/// - No implementation caches values unless DOC-74 §15.5 allows it
///   (CLI-backed sources only).
///
/// Test: `store_backend_errors_are_never_downgraded`.
pub trait SecretBackend: Send + Sync + fmt::Debug {
    /// The backend id, e.g. `keychain`.
    fn id(&self) -> BackendId;

    /// What this backend can do.
    fn capabilities(&self) -> Capabilities;

    /// Read `key` from `vault`.
    fn get(&self, vault: &VaultName, key: &SecretKey) -> Result<Option<SecretValue>, SecretsError>;

    /// Store `value` under `key` in `vault`, replacing any previous value.
    fn set(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &SecretValue,
    ) -> Result<(), SecretsError>;

    /// [`Self::set`], returning whether an entry existed before the write.
    ///
    /// Why: #14103 — a failed index write undoes a new entry by deleting it;
    /// an entry the index has no row for is not new, and must stay.
    /// What: one call, so a time limit covers the read and the write
    /// together. The default reads first; a failed read writes nothing.
    /// Test: `store_set_keeps_an_unindexed_item_when_the_index_publish_fails`.
    fn set_noting_prior(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &SecretValue,
    ) -> Result<bool, SecretsError> {
        let existed = self.get(vault, key)?.is_some();
        self.set(vault, key, value)?;
        Ok(existed)
    }

    /// Remove `key` from `vault`. Returns whether an entry existed.
    fn delete(&self, vault: &VaultName, key: &SecretKey) -> Result<bool, SecretsError>;

    /// Key names in `vault`, for backends with [`Capabilities::LIST_NAMES`].
    ///
    /// What: the default refuses with [`SecretsError::Unsupported`].
    fn list_names(&self, vault: &VaultName) -> Result<Vec<SecretKey>, SecretsError> {
        let _ = vault;
        Err(SecretsError::Unsupported {
            backend: self.id().to_string(),
            operation: "list_names",
        })
    }

    /// Whether this backend stores agent-control items (#10386).
    ///
    /// Why: a deny that cannot be stored must not read as stored; the
    /// caller then applies the migration mode's default instead.
    /// What: `false` by default. A backend returning `true` implements
    /// [`Self::control_item`] and [`Self::set_control_item`] for every
    /// [`ControlItem`].
    /// Test: `agent_denied_without_controls_follows_the_mode`.
    fn holds_agent_controls(&self) -> bool {
        false
    }

    /// Whether the control `item` is present for `key` in `vault`; `key` is
    /// `None` for a per-vault item.
    ///
    /// Why: #9070 — the agent rule lives in the backend, never in the 0600
    /// index JSON any same-uid process can edit. #10386: present means deny.
    /// What: `Ok(true)` only when the backend holds the item. A missing item
    /// is `Ok(false)`; a failed lookup is an `Err`, never a guess. The
    /// default is [`SecretsError::Unsupported`].
    /// Test: `store_default_backend_holds_no_agent_controls`,
    /// `agent_denied_fails_closed_when_the_lookup_fails`.
    fn control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
    ) -> Result<bool, SecretsError> {
        let _ = (vault, key);
        Err(SecretsError::Unsupported {
            backend: self.id().to_string(),
            operation: item.operation(),
        })
    }

    /// Create (`present`) or remove (`!present`) the control `item`.
    ///
    /// What: removing an item that is not there succeeds. The default is
    /// [`SecretsError::Unsupported`].
    /// Test: `store_default_backend_holds_no_agent_controls`.
    fn set_control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
        present: bool,
    ) -> Result<(), SecretsError> {
        let _ = (vault, key, present);
        Err(SecretsError::Unsupported {
            backend: self.id().to_string(),
            operation: item.operation(),
        })
    }
    /// The vault blob store under this backend, if it has one (#10524).
    ///
    /// Why: the server's unlock reads the whole blob once (one prompt) and
    /// `secrets.migrate` moves per-item Keychain items into it.
    /// What: `None` by default; the Keychain backend answers its store.
    /// Test: `blob_keychain_values_and_controls_share_the_blob`.
    #[doc(hidden)]
    fn blob_store(&self) -> Option<Arc<super::vault_blob::BlobStore>> {
        None
    }

    /// This backend as [`std::any::Any`], for a caller that needs its
    /// concrete type (#14103).
    ///
    /// Why: `secrets.vault_preview` and `secrets.vault_apply` are vault-level
    /// operations of the 1Password backend alone, reached through the same
    /// factory (and its enablement and sandbox checks) as every value call.
    /// What: `None` by default; the 1Password backend answers itself.
    /// Test: `server_vault_preview_and_apply_run_over_the_factory_backend`.
    #[doc(hidden)]
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }

    /// Prove this process can use the backend now, for `secrets.doctor`.
    ///
    /// Why: #10589 — the capability flags alone said the Keychain was
    /// available to a server that had no access to it.
    /// What: `Ok(())` by default; the Keychain writes and removes a probe
    /// item from the calling process.
    /// Test: `doctor_keychain_row_reports_no_session_from_the_server_probe`.
    fn probe(&self) -> Result<(), SecretsError> {
        Ok(())
    }
}

/// Whether this build links an OS Keychain backend (macOS only, #9064).
pub(crate) const KEYCHAIN_COMPILED: bool = cfg!(target_os = "macos");

/// The backend used when neither the project nor the machine config names
/// one (DOC-74 §6.1).
///
/// Why: owner ruling f5 (2026-10-06) — the Keychain is the default; the
/// 0600 file backend is the default only where no Keychain exists.
/// What: `keychain` on a build with a Keychain backend (macOS), `file`
/// otherwise. Decided at build time, never by probing the Keychain, so a
/// Keychain that fails at run time is never swapped for files.
/// Test: `store_default_backend_is_keychain_unless_none_is_compiled`.
pub fn default_backend() -> BackendId {
    default_backend_for(KEYCHAIN_COMPILED)
}

/// [`default_backend`] for a build that does or does not link a Keychain.
pub(crate) fn default_backend_for(keychain_compiled: bool) -> BackendId {
    if keychain_compiled {
        BackendId::keychain()
    } else {
        // #9326: ruling f5 — files only where no Keychain is compiled in.
        BackendId::file()
    }
}

/// Every backend this build can have stored a value in (#7519).
///
/// Why: A5 — `delete` must clear every backend that may hold a key, not
/// only the configured one. A backend this build does not link holds
/// nothing it wrote, and off macOS every Keychain call fails closed, so
/// including it would fail every delete there.
/// What: `keychain` on a build with a Keychain backend, then `file` on Unix.
/// Decided at build time, like [`default_backend`], never by probing.
/// Test: `store_local_backends_follow_the_build`.
pub fn local_backends() -> Vec<BackendId> {
    local_backends_for(KEYCHAIN_COMPILED)
}

/// [`local_backends`] for a build that does or does not link a Keychain.
pub(crate) fn local_backends_for(keychain_compiled: bool) -> Vec<BackendId> {
    let mut ids = Vec::with_capacity(2);
    if keychain_compiled {
        ids.push(BackendId::keychain());
    }
    if cfg!(unix) {
        ids.push(BackendId::file());
    }
    ids
}

/// Whether this build links the 1Password and Keeper backends (#7519).
pub(crate) const CLI_BACKENDS_COMPILED: bool = cfg!(all(unix, feature = "cli-backends"));

/// Every CLI-backed backend this build links, in a fixed order (#7519).
///
/// What: `onepassword`, then `keeper` (#7519 P3), so the delete sweep
/// reaches Keeper wherever it reaches 1Password.
/// Test: `server_doctor_lists_onepassword_without_spawning`,
/// `server_doctor_lists_keeper_without_spawning`.
pub fn cli_backends() -> Vec<BackendId> {
    if CLI_BACKENDS_COMPILED {
        vec![BackendId::onepassword(), BackendId::keeper()]
    } else {
        Vec::new()
    }
}

/// Every write-only sync target this build links, in a fixed order (#9069).
///
/// Why: D12 — a sync target is never swept by `delete` and never a store,
/// so it stays out of [`cli_backends`], which drives the delete sweep.
/// What: `github-actions` and `vercel` on a build that links the CLI
/// backends; empty otherwise.
/// Test: `server_doctor_lists_sync_targets_without_spawning`,
/// `server_doctor_lists_the_vercel_target_without_spawning`.
pub fn sync_targets() -> Vec<BackendId> {
    if CLI_BACKENDS_COMPILED {
        vec![BackendId::github_actions(), BackendId::vercel()]
    } else {
        Vec::new()
    }
}

/// Open the sync target `id` to push into the repository `identity`
/// (#9069).
///
/// Why: D6 and ruling 74 — only the account's own machine config enables a
/// push, and the destination is the checkout's origin remote, never a vault
/// name or a config file's choice.
/// What: `github-actions` reads `machine_config` and opens only when its
/// `secrets.github_actions:` section is present, else
/// [`SecretsError::BackendNotEnabled`]; `gh` comes from the section's
/// `program` pin or the first of the fixed system directories that holds
/// one, never a `PATH`, else [`SecretsError::CliNotInstalled`]. `vercel`
/// opens only when its `secrets.vercel:` section maps the checkout's
/// `<owner>/<repo>` to a project and pins `program`; each push runs in an
/// empty directory under `work_root` (#9069 PR 2). Any other id, and every
/// id on a build without `cli-backends`, is
/// [`SecretsError::UnknownBackend`]. Opening spawns nothing.
/// Test: `github_open_requires_the_machine_section`,
/// `vercel_without_a_mapping_is_refused_before_any_spawn`.
pub fn open_sync_target_at(
    id: &BackendId,
    machine_config: &Path,
    identity: &RemoteIdentity,
    work_root: &Path,
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    open_sync_target_at_in(id, machine_config, identity, work_root, &onepassword_dirs())
}

/// [`open_sync_target_at`], searching `dirs` for the CLI.
///
/// What: the production `dirs` are the fixed system directories the
/// 1Password backend searches; a test names its own.
pub(crate) fn open_sync_target_at_in(
    id: &BackendId,
    machine_config: &Path,
    identity: &RemoteIdentity,
    work_root: &Path,
    dirs: &[PathBuf],
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    match id.as_str() {
        BackendId::GITHUB_ACTIONS => open_github_actions(machine_config, identity, dirs),
        BackendId::VERCEL => open_vercel(machine_config, identity, work_root),
        _ => Err(SecretsError::UnknownBackend {
            backend: id.to_string(),
        }),
    }
}

/// Whether sync target `id` would open from `machine_config`, for any
/// repository (#9069).
///
/// Why: doctor reports a sync target with or without a project, so it
/// cannot name a destination, and it never spawns a CLI.
/// What: [`open_sync_target_at`]'s checks without the destination; `Ok`
/// carries the capabilities a push opens with.
/// Test: `server_doctor_lists_sync_targets_without_spawning`.
#[cfg(feature = "server")]
pub(crate) fn sync_target_ready(
    id: &BackendId,
    machine_config: &Path,
) -> Result<Capabilities, SecretsError> {
    match id.as_str() {
        #[cfg(all(unix, feature = "cli-backends"))]
        BackendId::GITHUB_ACTIONS => {
            super::github_actions::ready(machine_config, &onepassword_dirs())
        }
        #[cfg(all(unix, feature = "cli-backends"))]
        BackendId::VERCEL => super::vercel::ready(machine_config),
        _ => {
            let _ = machine_config;
            Err(SecretsError::UnknownBackend {
                backend: id.to_string(),
            })
        }
    }
}

/// The GitHub Actions sync target, when this machine enables it.
#[cfg(all(unix, feature = "cli-backends"))]
fn open_github_actions(
    machine_config: &Path,
    identity: &RemoteIdentity,
    dirs: &[PathBuf],
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    super::github_actions::open_in(machine_config, identity, dirs)
}

/// No GitHub Actions sync target without `cli-backends`.
#[cfg(not(all(unix, feature = "cli-backends")))]
fn open_github_actions(
    _machine_config: &Path,
    _identity: &RemoteIdentity,
    _dirs: &[PathBuf],
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    Err(SecretsError::UnknownBackend {
        backend: BackendId::GITHUB_ACTIONS.to_string(),
    })
}

/// The Vercel sync target, when this machine enables it and maps the
/// checkout (#9069 PR 2).
#[cfg(all(unix, feature = "cli-backends"))]
fn open_vercel(
    machine_config: &Path,
    identity: &RemoteIdentity,
    work_root: &Path,
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    super::vercel::open_in(machine_config, identity, work_root)
}

/// No Vercel sync target without `cli-backends`.
#[cfg(not(all(unix, feature = "cli-backends")))]
fn open_vercel(
    _machine_config: &Path,
    _identity: &RemoteIdentity,
    _work_root: &Path,
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    Err(SecretsError::UnknownBackend {
        backend: BackendId::VERCEL.to_string(),
    })
}

/// Every backend a `delete` must clear on this machine (#7519).
///
/// Why: P1 carry-over (a) — after a `copy` or a backend switch, 1Password
/// or Keeper can hold a key the configured backend does not. A CLI backend opens only
/// when the machine config enables it, so the enabled set is every CLI
/// backend that can hold a value this server wrote.
/// What: [`local_backends`], then each of [`cli_backends`] that `machine`
/// enables ([`MachineSecretsConfig::enables`]). With no machine config, the
/// local backends only. Costs one CLI listing per enabled CLI backend on
/// every delete, plus one CLI delete per item it holds.
/// Test: `server_delete_sweeps_onepassword_when_the_machine_enables_it`,
/// `server_delete_skips_onepassword_when_the_machine_does_not_enable_it`,
/// `server_delete_sweeps_keeper_when_the_machine_enables_it`.
pub fn swept_backends(machine: Option<&MachineSecretsConfig>) -> Vec<BackendId> {
    let mut ids = local_backends();
    ids.extend(
        cli_backends()
            .into_iter()
            .filter(|id| machine.is_some_and(|m| m.enables(id))),
    );
    ids
}

/// The implementation for a configured backend id.
///
/// Why: config names a backend (DOC-74 §6.1); this is the one place that name
/// becomes code. A name this build does not implement fails closed rather
/// than falling back to the Keychain.
/// What: `keychain` → [`KeychainBackend`]; `file` → the value-file backend
/// at its default location (Unix; elsewhere [`SecretsError::UnknownBackend`]);
/// `onepassword` → [`open_backend_at`] with the machine config and template
/// directory under `$HOME`, which resolves `$HOME` for that id only, no
/// token overlay — an in-process caller's `op` inherits its environment —
/// and `op` from the machine pin or the fixed system directories (#7524
/// P2-M2); `keeper` →
/// [`open_backend_at`]'s Keeper arm with the machine config under `$HOME`;
/// anything else → [`SecretsError::UnknownBackend`].
/// Test: `store_open_backend_knows_keychain_and_file`.
pub fn open_backend(id: &BackendId) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    open_backend_from(
        id,
        open_keychain,
        open_file,
        open_onepassword_at_home,
        open_keeper_at_home,
    )
}

/// [`open_backend`], with a CLI backend's machine config, template
/// directory and service-account token given (#7519).
///
/// Why: the server names its machine config by flag, keeps template files
/// beside its index, and strips the token from its own environment at
/// start; opening through `$HOME` and the environment would miss all three.
/// What: `keychain` and `file` as [`open_backend`]. `onepassword` reads
/// `machine_config` and opens only when [`MachineSecretsConfig::enables`]
/// says it is enabled, else [`SecretsError::BackendNotEnabled`]; it then
/// takes `op` from the machine config's `program` pin, or else from the
/// first of a fixed list of system directories that holds one, never from
/// a `PATH` (#7524 P2-M2), else [`SecretsError::CliNotInstalled`]. `keeper`
/// reads the same `machine_config` the same way and takes its program and
/// Commander config file from it (#7519 P3). A build without
/// `cli-backends` answers [`SecretsError::UnknownBackend`] for both.
/// Opening spawns nothing.
/// Test: `server_backends_for_opens_onepassword_only_when_enabled`,
/// `onepassword_open_requires_machine_enablement`,
/// `server_backends_for_opens_keeper_only_when_enabled`.
pub fn open_backend_at(
    id: &BackendId,
    machine_config: &Path,
    template_root: &Path,
    onepassword_token: Option<SecretValue>,
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    open_backend_at_in(
        id,
        machine_config,
        template_root,
        onepassword_token,
        &onepassword_dirs(),
    )
}

/// [`open_backend_at`], searching `op_dirs` for `op` instead of the
/// production system directories (#7524 P2-M2).
///
/// Why: the server's factory takes the list as a value, so a test can name
/// its own directories and never depend on, or run, the host's `op`.
/// Test: `server_backends_for_opens_onepassword_only_when_enabled`.
pub(crate) fn open_backend_at_in(
    id: &BackendId,
    machine_config: &Path,
    template_root: &Path,
    onepassword_token: Option<SecretValue>,
    op_dirs: &[PathBuf],
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    open_backend_from(
        id,
        open_keychain,
        open_file,
        || open_onepassword(machine_config, template_root, onepassword_token, op_dirs),
        || open_keeper(machine_config),
    )
}

/// The 1Password system directories this build searches for `op`.
#[cfg(all(unix, feature = "cli-backends"))]
fn onepassword_dirs() -> Vec<PathBuf> {
    super::program::onepassword_dirs()
}

/// No 1Password backend, so no directory to search.
#[cfg(not(all(unix, feature = "cli-backends")))]
fn onepassword_dirs() -> Vec<PathBuf> {
    Vec::new()
}

/// [`open_backend`] with each opener injected.
///
/// Why: #9326 — a Keychain failure must surface as itself and never fall
/// through to the file backend. Injecting the openers lets a test hand in a
/// failing Keychain and prove the file opener is never called. #7519: the
/// same holds for 1Password and Keeper, whose failures never reach another
/// opener.
/// What: each id calls only its own opener and returns its result as-is.
/// Test: `store_keychain_failure_never_falls_through_to_file`,
/// `store_onepassword_opens_only_through_its_own_opener`,
/// `store_keeper_opens_only_through_its_own_opener`.
pub(crate) fn open_backend_from(
    id: &BackendId,
    keychain: impl FnOnce() -> Result<Arc<dyn SecretBackend>, SecretsError>,
    file: impl FnOnce() -> Result<Arc<dyn SecretBackend>, SecretsError>,
    onepassword: impl FnOnce() -> Result<Arc<dyn SecretBackend>, SecretsError>,
    keeper: impl FnOnce() -> Result<Arc<dyn SecretBackend>, SecretsError>,
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    match id.as_str() {
        // #9326: never `keychain().or_else(|_| file())` — no silent downgrade.
        BackendId::KEYCHAIN => keychain(),
        BackendId::FILE => file(),
        // #7519: no fallback either; a locked 1Password is an error.
        BackendId::ONEPASSWORD => onepassword(),
        // #7519 P3: likewise for Keeper.
        BackendId::KEEPER => keeper(),
        _ => Err(SecretsError::UnknownBackend {
            backend: id.to_string(),
        }),
    }
}

/// The OS Keychain backend. Opening touches no Keychain item.
fn open_keychain() -> Result<Arc<dyn SecretBackend>, SecretsError> {
    Ok(Arc::new(KeychainBackend::new()))
}

/// The 1Password backend, when this machine enables it.
#[cfg(all(unix, feature = "cli-backends"))]
fn open_onepassword(
    machine_config: &Path,
    template_root: &Path,
    token: Option<SecretValue>,
    op_dirs: &[PathBuf],
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    super::onepassword::open_in(machine_config, template_root, token, op_dirs)
}

/// [`open_onepassword`] with the machine config and template directory
/// under `$HOME`, resolved only when `onepassword` is the id opened.
#[cfg(all(unix, feature = "cli-backends"))]
fn open_onepassword_at_home() -> Result<Arc<dyn SecretBackend>, SecretsError> {
    let home = super::platform::home_dir()?;
    // #7524 P2-M2: the fixed system directories, never the caller's `PATH`.
    open_onepassword(
        &home.join(super::config::MACHINE_CONFIG_SUBPATH),
        &home.join(super::cli::TMP_SUBDIR),
        None,
        &onepassword_dirs(),
    )
}

/// No 1Password backend without `cli-backends`.
#[cfg(not(all(unix, feature = "cli-backends")))]
fn open_onepassword(
    _machine_config: &Path,
    _template_root: &Path,
    _token: Option<SecretValue>,
    _op_dirs: &[PathBuf],
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    open_onepassword_at_home()
}

/// No 1Password backend without `cli-backends`.
#[cfg(not(all(unix, feature = "cli-backends")))]
fn open_onepassword_at_home() -> Result<Arc<dyn SecretBackend>, SecretsError> {
    Err(SecretsError::UnknownBackend {
        backend: BackendId::ONEPASSWORD.to_string(),
    })
}

/// The Keeper backend, when this machine enables it (#7519 P3).
#[cfg(all(unix, feature = "cli-backends"))]
fn open_keeper(machine_config: &Path) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    super::keeper::open(machine_config)
}

/// [`open_keeper`] with the machine config under `$HOME`, resolved only
/// when `keeper` is the id opened.
#[cfg(all(unix, feature = "cli-backends"))]
fn open_keeper_at_home() -> Result<Arc<dyn SecretBackend>, SecretsError> {
    let home = super::platform::home_dir()?;
    open_keeper(&home.join(super::config::MACHINE_CONFIG_SUBPATH))
}

/// No Keeper backend without `cli-backends`.
#[cfg(not(all(unix, feature = "cli-backends")))]
fn open_keeper(_machine_config: &Path) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    open_keeper_at_home()
}

/// No Keeper backend without `cli-backends`.
#[cfg(not(all(unix, feature = "cli-backends")))]
fn open_keeper_at_home() -> Result<Arc<dyn SecretBackend>, SecretsError> {
    Err(SecretsError::UnknownBackend {
        backend: BackendId::KEEPER.to_string(),
    })
}

/// The file backend at `~/.trusty-tools/trusty-secrets/values/`.
#[cfg(unix)]
fn open_file() -> Result<Arc<dyn SecretBackend>, SecretsError> {
    Ok(Arc::new(super::FileBackend::default_location()?))
}

/// No file backend off Unix: its mode and owner checks need Unix metadata.
#[cfg(not(unix))]
fn open_file() -> Result<Arc<dyn SecretBackend>, SecretsError> {
    Err(SecretsError::UnknownBackend {
        backend: BackendId::FILE.to_string(),
    })
}
