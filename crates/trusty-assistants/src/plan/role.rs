//! The plan host role: whether `ta plan run` may fire plans on this host.
//!
//! Why: the dev and the prod host each keep their own copy of every
//! `plans.jsonl`, and the store lock (`super::tick`) covers one file on one
//! host. Two hosts running `ta plan run` would each fire every slot, so only
//! the host whose role is `prod` may run the scheduler. See #14729.
//! What: the role is one word, `prod` or `dev`, in [`ROLE_FILE`] in the
//! trusty-agents data directory (`TRUSTY_DATA_DIR_OVERRIDE` honoured). That
//! directory is host-local, so a copied assistants tree never carries the
//! role to another host. [`read`] answers a [`RoleRead`], and
//! [`RoleRead::refusal`] is `None` only for `prod`: a missing file, `dev`, an
//! unknown word and an unreadable file all refuse. `ta plan run` reads it at
//! start and before every pass, `ta plan tick` before it posts.
//! [`write_if_missing`] is the install path's one write (`ta plan
//! install-agent`); [`write`] is the owner's `ta plan role set prod|dev`. No
//! assistant tool reaches either. Because the install writes prod on any host
//! with no role, a dev host must get `dev` (`ta plan role set dev`) BEFORE
//! its first install of a `ta` that has this guard.
//! Test: `super::tests::role_tests`; `tests/plan_run_processes.rs` for the
//! runner and the install path.

use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use thiserror::Error;
use trusty_agents_common::health::AGENTS_APP_NAME;

/// The role file's name in the trusty-agents data directory.
pub const ROLE_FILE: &str = "plan-host-role";

/// The data directory's mode when the role write creates it: the ask
/// daemons' socket directory is the same directory and must be 0700.
const DATA_DIR_MODE: u32 = 0o700;

/// A host's plan role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostRole {
    /// The one host whose `ta plan run` fires plans.
    Prod,
    /// A host whose `ta plan run` refuses to fire.
    Dev,
}

impl HostRole {
    /// The role `word` names; `None` for any other word (case counts).
    /// Test: `super::tests::role_tests::only_prod_and_dev_are_roles`.
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "prod" => Some(Self::Prod),
            "dev" => Some(Self::Dev),
            _ => None,
        }
    }

    /// The word the role file holds.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prod => "prod",
            Self::Dev => "dev",
        }
    }
}

/// What the role file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoleRead {
    /// A known role.
    Set(HostRole),
    /// No role file.
    Missing,
    /// A file whose trimmed text is no role; the text.
    Unknown(String),
}

impl RoleRead {
    /// One word for `ta plan role`: the role, `unset` or `unknown`.
    pub fn word(&self) -> &'static str {
        match self {
            Self::Set(role) => role.as_str(),
            Self::Missing => "unset",
            Self::Unknown(_) => "unknown",
        }
    }

    /// Why `ta plan run` must not fire here, read from `path`; `None` only
    /// for `prod`.
    /// Test: `super::tests::role_tests::only_a_prod_role_lets_the_runner_fire`.
    pub fn refusal(&self, path: &Path) -> Option<String> {
        let shown = path.display();
        let bin = crate::cli::BIN_NAME;
        match self {
            Self::Set(HostRole::Prod) => None,
            Self::Set(HostRole::Dev) => Some(format!(
                "this host's plan role is dev ({shown}); plans fire only on the prod host"
            )),
            Self::Missing => Some(format!(
                "this host has no plan role ({shown} is absent); `{bin} plan install-agent` \
                 writes prod when none is set, or set it with `{bin} plan role set prod|dev`"
            )),
            Self::Unknown(word) => Some(format!(
                "unknown plan role `{word}` in {shown}; expected prod or dev"
            )),
        }
    }
}

/// What [`write_if_missing`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Adopted {
    /// No role was set; `prod` was written.
    Written,
    /// A role file was there and is unchanged; what it says.
    Kept(RoleRead),
}

/// Why the role file could not be found, read or written.
#[derive(Debug, Error)]
pub enum RoleError {
    /// The data directory could not be resolved.
    #[error("plan host role: cannot resolve the data directory: {0}")]
    DataDir(String),
    /// A file operation on the role file or its directory failed.
    #[error("plan host role: {what} {}: {source}", path.display())]
    Io {
        /// The operation.
        what: &'static str,
        /// The path it was on.
        path: PathBuf,
        /// The failure.
        #[source]
        source: std::io::Error,
    },
}

impl RoleError {
    fn io<'a>(what: &'static str, path: &'a Path) -> impl FnOnce(std::io::Error) -> Self + 'a {
        move |source| Self::Io {
            what,
            path: path.to_path_buf(),
            source,
        }
    }
}

/// The role file this process reads: [`ROLE_FILE`] in the trusty-agents data
/// directory, which it does not create.
pub fn path() -> Result<PathBuf, RoleError> {
    trusty_common::resolve_data_dir_no_create(AGENTS_APP_NAME)
        .map(|dir| dir.join(ROLE_FILE))
        .map_err(|e| RoleError::DataDir(format!("{e:#}")))
}

/// The role file the runner of an installed plist reads: under `base`, the
/// `TRUSTY_DATA_DIR_OVERRIDE` the plist sets, else [`path`].
/// Test: `super::tests::role_tests::the_role_file_follows_the_data_dir_base`.
pub fn path_under(base: Option<&Path>) -> Result<PathBuf, RoleError> {
    match base {
        Some(base) => Ok(base.join(AGENTS_APP_NAME).join(ROLE_FILE)),
        None => path(),
    }
}

/// What the role file at `path` says; a missing file is [`RoleRead::Missing`].
/// Test: `super::tests::role_tests::a_role_file_is_read_trimmed_and_strict`.
pub fn read(path: &Path) -> Result<RoleRead, RoleError> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let word = text.trim();
            Ok(HostRole::parse(word)
                .map_or_else(|| RoleRead::Unknown(word.to_string()), RoleRead::Set))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(RoleRead::Missing),
        Err(e) => Err(RoleError::io("read", path)(e)),
    }
}

/// Why `ta plan run` must not fire on this host; `None` on a prod host. An
/// unresolvable or unreadable role file refuses too.
/// Test: `a_dev_host_refuses_to_fire_and_writes_nothing` (`tests/plan_run_processes.rs`).
pub fn refusal_here() -> Option<String> {
    let path = match path() {
        Ok(path) => path,
        Err(e) => return Some(e.to_string()),
    };
    match read(&path) {
        Ok(found) => found.refusal(&path),
        Err(e) => Some(e.to_string()),
    }
}

/// Create the data directory holding `path` at [`DATA_DIR_MODE`] if absent.
fn ensure_dir(path: &Path) -> Result<(), RoleError> {
    let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Ok(());
    };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(DATA_DIR_MODE)
        .create(dir)
        .map_err(RoleError::io("create", dir))
}

/// Set the role at `path` to `role`, replacing any role there.
///
/// What: writes `<role>\n` to a sibling temporary file and renames it over
/// `path`, so a reader sees the old role or the new one, never a part.
/// Test: `super::tests::role_tests::set_replaces_a_role_and_write_if_missing_keeps_it`.
pub fn write(path: &Path, role: HostRole) -> Result<(), RoleError> {
    ensure_dir(path)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{}\n", role.as_str())).map_err(RoleError::io("write", &tmp))?;
    std::fs::rename(&tmp, path).map_err(RoleError::io("rename onto", path))
}

/// Write `prod` at `path` when no role file is there; else keep it.
///
/// Why: the install path is where a host becomes the plan scheduler today, so
/// the host that already fires plans gets `prod` at its next install with no
/// manual step, and a role the owner set is never overwritten. A dev host
/// therefore needs `dev` before its first install of this guard.
/// What: writes `prod\n` whole to a sibling temporary file, then hard-links
/// it onto `path`; the link fails when `path` exists, so a role set between
/// the read and the link is kept, and `path` never holds a part of a line.
/// An empty file (whitespace only) is no role anyone set, so it is replaced.
/// Test: `super::tests::role_tests::set_replaces_a_role_and_write_if_missing_keeps_it`,
/// `super::tests::role_tests::an_empty_role_file_is_replaced_by_the_install_write`,
/// `the_install_path_writes_prod_and_the_runner_fires` (`tests/plan_run_processes.rs`).
pub fn write_if_missing(path: &Path) -> Result<Adopted, RoleError> {
    match read(path)? {
        RoleRead::Missing => {}
        RoleRead::Unknown(word) if word.is_empty() => {
            write(path, HostRole::Prod)?;
            return Ok(Adopted::Written);
        }
        found => return Ok(Adopted::Kept(found)),
    }
    ensure_dir(path)?;
    let tmp = path.with_extension(format!("new.{}", std::process::id()));
    std::fs::write(&tmp, format!("{}\n", HostRole::Prod.as_str()))
        .map_err(RoleError::io("write", &tmp))?;
    let linked = std::fs::hard_link(&tmp, path);
    // The temporary name only; `path` keeps its own link to the file.
    let removed = std::fs::remove_file(&tmp).map_err(RoleError::io("remove", &tmp));
    match linked {
        Ok(()) => removed.map(|()| Adopted::Written),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(Adopted::Kept(read(path)?)),
        Err(e) => Err(RoleError::io("link onto", path)(e)),
    }
}
