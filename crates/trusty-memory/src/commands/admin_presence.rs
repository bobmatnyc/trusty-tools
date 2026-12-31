//! The operator-presence check of `trusty-memory-admin` (#14843, refs
//! #14699).
//!
//! Why: owner ruling 2026-12-31, "close the admin isolation gap before
//! shipping". The agent check refuses a caller with Claude Code in its
//! ancestry, but an agent can start the binary detached, with no agent above
//! it. A person at the Mac must approve each run.
//! What: [`run_present`] asks an [`Authenticator`] with a prompt that names
//! the verb and its arguments ([`presence_prompt`]). Anything but
//! [`PresenceOutcome::Granted`] is [`PresenceRefused`], and the verb does not
//! run. [`authenticator`] is the production seam, [`LocalAuthenticator`]
//! (Touch ID, else the login password; `Unavailable` over SSH and off macOS).
//! A debug build with the test-only `admin-presence-fake` feature also reads
//! `TRUSTY_MEMORY_ADMIN_TEST_PRESENCE`; a release build has no such code.
//! Test: `admin_presence_tests.rs`; the binary in `palace_backup_9282.rs`
//! (`admin_binary_refuses_without_presence_and_writes_nothing`).

use std::future::Future;

use anyhow::Result;
use trusty_common::presence_local::{Authenticator, LocalAuthenticator, PresenceOutcome};

use super::admin_cli::AdminCommand;

/// The exit code of a presence refusal. The agent check's refusal exits 1.
pub const PRESENCE_REFUSED_EXIT: u8 = 77;

/// The presence check did not grant the run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "trusty-memory-admin refuses: operator presence was not confirmed ({0}). Run it from a \
     terminal on the Mac and approve the Touch ID or password prompt. Nothing was opened or \
     written."
)]
pub struct PresenceRefused(pub String);

/// The prompt text: the verb as typed, then every parsed argument.
///
/// Why: the person approving must see what they approve, not a generic
/// "trusty-memory-admin wants to run".
/// Test: `the_prompt_names_the_verb_and_its_arguments`.
pub fn presence_prompt(command: &AdminCommand) -> String {
    let verb = match command {
        AdminCommand::Import { .. } => "import",
        AdminCommand::KgRebuild(_) => "kg-rebuild",
        AdminCommand::Rooms { .. } => "rooms",
        AdminCommand::Palace { .. } => "palace",
        AdminCommand::Audit(_) => "audit",
        AdminCommand::BackfillReport(_) => "backfill-report",
        AdminCommand::Doctor => "doctor",
    };
    format!("run trusty-memory-admin {verb} with {command:?}")
}

/// Ask `auth`, then run `command` through `run` only on `Granted`.
///
/// Why: a refusal must have no side effect, so the check runs before `run`
/// is called and nothing else happens on the refusal path.
/// What: `Declined` (cancelled, failed, timed out) and `Unavailable` (SSH, no
/// GUI session, off macOS, an error building the prompt) are both
/// [`PresenceRefused`].
/// Test: `granted_presence_runs_the_verb`,
/// `declined_presence_refuses_and_runs_nothing`,
/// `unavailable_presence_refuses_and_runs_nothing`,
/// `off_macos_the_local_authenticator_refuses`.
pub async fn run_present<F, Fut>(
    command: AdminCommand,
    auth: &dyn Authenticator,
    run: F,
) -> Result<()>
where
    F: FnOnce(AdminCommand) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    match auth.authenticate(&presence_prompt(&command)) {
        PresenceOutcome::Granted => run(command).await,
        PresenceOutcome::Declined(why) => Err(PresenceRefused(format!("declined: {why}")).into()),
        PresenceOutcome::Unavailable(why) => {
            Err(PresenceRefused(format!("unavailable: {why}")).into())
        }
    }
}

/// The authenticator `run_admin` asks.
///
/// Why: production must always reach the real prompt. What: a release build
/// returns [`LocalAuthenticator`] unconditionally, because the test seam is
/// compiled only under `cfg(all(feature = "admin-presence-fake",
/// debug_assertions))`.
/// Test: by reading the cfg; the debug seam in `palace_backup_9282.rs`.
pub fn authenticator() -> Box<dyn Authenticator> {
    // See #14843: the integration tests' seam; absent from a release build.
    #[cfg(all(feature = "admin-presence-fake", debug_assertions))]
    if let Some(fake) = test_seam::from_env() {
        return fake;
    }
    Box::new(LocalAuthenticator)
}

/// The integration tests' presence answer (#14843). Debug builds with the
/// test-only feature only.
///
/// Why: `cargo test` leaves this debug binary in a shared target directory,
/// where a detached worker could run it. So `granted` holds only for a data
/// dir inside the temp directory, which no real palace uses.
#[cfg(all(feature = "admin-presence-fake", debug_assertions))]
mod test_seam {
    use std::path::{Path, PathBuf};

    use trusty_common::presence_local::{Authenticator, PresenceOutcome};

    /// `granted`, `declined`, or anything else for `Unavailable`.
    const VAR: &str = "TRUSTY_MEMORY_ADMIN_TEST_PRESENCE";

    /// A fixed answer.
    struct Scripted(PresenceOutcome);

    impl Authenticator for Scripted {
        fn authenticate(&self, _reason: &str) -> PresenceOutcome {
            self.0.clone()
        }
    }

    /// The scripted answer from the environment, or `None` for the real
    /// prompt.
    pub(super) fn from_env() -> Option<Box<dyn Authenticator>> {
        let value = std::env::var(VAR).ok()?;
        // See #14843: the data dir the admin verbs open, from the resolver
        // they call (`resolve_data_dir`, here without creating it), never a
        // second parse of the variable. Only an active override counts.
        let data_dir = crate::is_data_dir_override_active()
            .then(|| trusty_common::resolve_data_dir_no_create("trusty-memory").ok())
            .flatten();
        // See #14843: never `std::env::temp_dir()`, which follows `TMPDIR`.
        let temp = temp_root();
        let outcome = scripted(&value, data_dir.as_deref(), temp.as_deref())?;
        Some(Box::new(Scripted(outcome)))
    }

    /// The canonical temp root, from a source the environment cannot move.
    ///
    /// What: on macOS `confstr(_CS_DARWIN_USER_TEMP_DIR)`, the per-user
    /// `/var/folders/.../T/`; elsewhere `/tmp`. `None` when confstr fails or
    /// the root cannot be canonicalized, which grants nothing.
    /// Test: `the_seam_ignores_tmpdir`.
    fn temp_root() -> Option<PathBuf> {
        os_temp_root()?.canonicalize().ok()
    }

    #[cfg(target_os = "macos")]
    fn os_temp_root() -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let name = libc::_CS_DARWIN_USER_TEMP_DIR;
        // SAFETY: a null buffer of length 0 asks confstr for the size only.
        let len = unsafe { libc::confstr(name, std::ptr::null_mut(), 0) };
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len];
        // SAFETY: `buf` is writable for `len` bytes, the size confstr asked for.
        let got = unsafe { libc::confstr(name, buf.as_mut_ptr().cast(), len) };
        if got == 0 || got > len {
            return None;
        }
        // `got` counts the trailing NUL.
        buf.truncate(got - 1);
        Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
    }

    #[cfg(not(target_os = "macos"))]
    fn os_temp_root() -> Option<PathBuf> {
        Some(PathBuf::from("/tmp"))
    }

    /// The seam's decision.
    ///
    /// What: `granted` answers `Granted` only when [`inside_temp`] holds for
    /// `data_dir`, else `None` (the real prompt). `declined` and any other
    /// value answer a refusal anywhere, since a refusal grants nothing.
    /// Test: `the_seam_grants_only_for_a_data_dir_inside_temp`,
    /// `a_symlink_out_of_temp_does_not_grant`.
    fn scripted(
        value: &str,
        data_dir: Option<&Path>,
        temp: Option<&Path>,
    ) -> Option<PresenceOutcome> {
        match value {
            // See #14843: never `granted` for a data dir outside temp.
            "granted" => inside_temp(data_dir, temp).then_some(PresenceOutcome::Granted),
            "declined" => Some(PresenceOutcome::Declined("test seam: declined".to_owned())),
            other => Some(PresenceOutcome::Unavailable(format!("test seam: {other}"))),
        }
    }

    /// Whether the resolved data dir lies strictly inside `temp`.
    ///
    /// What: `temp` is already canonical ([`temp_root`]). The data dir's
    /// parent must exist and canonicalize strictly inside `temp`; the data
    /// dir itself must too when it exists. A data dir that does not exist yet
    /// is created by the verb as one new entry under that checked parent, so
    /// no symlink can redirect it at check time. A missing parent, a missing
    /// root, no data dir, or any canonicalize error is `false`.
    fn inside_temp(data_dir: Option<&Path>, temp: Option<&Path>) -> bool {
        let (Some(dir), Some(temp)) = (data_dir, temp) else {
            return false;
        };
        let inside = |path: &Path| {
            path.canonicalize()
                .is_ok_and(|p| p.starts_with(temp) && p != temp)
        };
        let Some(parent) = dir.parent() else {
            return false;
        };
        let dir_ok = match dir.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
            Ok(_) => inside(dir),
        };
        inside(parent) && dir_ok
    }
}

#[cfg(test)]
#[path = "admin_presence_tests.rs"]
mod tests;
