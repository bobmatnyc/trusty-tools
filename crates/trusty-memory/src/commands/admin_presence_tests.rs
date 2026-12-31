//! Tests for the operator-presence check (#14843, refs #14699).

use std::cell::{Cell, RefCell};

use clap::Parser;
use trusty_common::presence_local::{Authenticator, PresenceOutcome};

use super::{PresenceRefused, presence_prompt, run_present};
use crate::commands::admin_cli::{AdminCli, AdminCommand};

/// A fixed answer that records every prompt it was shown.
struct FakeAuth {
    outcome: PresenceOutcome,
    prompts: RefCell<Vec<String>>,
}

impl FakeAuth {
    fn new(outcome: PresenceOutcome) -> Self {
        Self {
            outcome,
            prompts: RefCell::new(Vec::new()),
        }
    }
}

impl Authenticator for FakeAuth {
    fn authenticate(&self, reason: &str) -> PresenceOutcome {
        self.prompts.borrow_mut().push(reason.to_owned());
        self.outcome.clone()
    }
}

fn parse(args: &[&str]) -> AdminCommand {
    let argv = std::iter::once("trusty-memory-admin").chain(args.iter().copied());
    AdminCli::try_parse_from(argv).expect("parses").command
}

/// Run `palace backup p` under `auth`; returns the result and whether the
/// verb ran.
async fn backup_under(auth: &dyn Authenticator) -> (anyhow::Result<()>, bool) {
    let ran = Cell::new(false);
    let result = run_present(parse(&["palace", "backup", "p"]), auth, |_| async {
        ran.set(true);
        Ok(())
    })
    .await;
    (result, ran.get())
}

/// The refusal inside `result`, which must be a [`PresenceRefused`].
fn refusal(result: anyhow::Result<()>) -> PresenceRefused {
    let err = result.expect_err("refused");
    err.downcast_ref::<PresenceRefused>()
        .cloned()
        .unwrap_or_else(|| panic!("not a presence refusal: {err:?}"))
}

/// Why: #14843 — a granted check runs the verb, once.
/// Test: itself.
#[tokio::test]
async fn granted_presence_runs_the_verb() {
    let auth = FakeAuth::new(PresenceOutcome::Granted);
    let (result, ran) = backup_under(&auth).await;
    assert!(result.is_ok(), "{result:?}");
    assert!(ran, "the verb ran");
    assert_eq!(auth.prompts.borrow().len(), 1);
}

/// Why: #14843 — a cancelled, failed or timed-out prompt refuses, and the
/// verb never runs, so no store opens and no file is written.
/// Test: itself.
#[tokio::test]
async fn declined_presence_refuses_and_runs_nothing() {
    let auth = FakeAuth::new(PresenceOutcome::Declined("cancelled".into()));
    let (result, ran) = backup_under(&auth).await;
    assert!(!ran, "the verb must not run");
    let refused = refusal(result);
    assert_eq!(refused.0, "declined: cancelled");
    assert!(
        refused
            .to_string()
            .contains("Nothing was opened or written")
    );
}

/// Why: #14843 — no prompt can reach a person (SSH, no GUI session): refuse.
/// Test: itself.
#[tokio::test]
async fn unavailable_presence_refuses_and_runs_nothing() {
    let auth = FakeAuth::new(PresenceOutcome::Unavailable("over SSH".into()));
    let (result, ran) = backup_under(&auth).await;
    assert!(!ran, "the verb must not run");
    assert_eq!(refusal(result).0, "unavailable: over SSH");
}

/// Why: #14843 — off macOS the production authenticator has no prompt, so
/// the admin binary refuses every verb there. Runs on the Linux build host.
/// Test: itself.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn off_macos_the_local_authenticator_refuses() {
    let auth = trusty_common::presence_local::LocalAuthenticator;
    let (result, ran) = backup_under(&auth).await;
    assert!(!ran, "the verb must not run");
    assert!(refusal(result).0.starts_with("unavailable: "));
}

/// Why: #14843 — the person approving sees the exact verb and arguments.
/// Test: itself.
#[tokio::test]
async fn the_prompt_names_the_verb_and_its_arguments() {
    let command = parse(&["palace", "backup", "my-palace", "--dest", "snap-1"]);
    let prompt = presence_prompt(&command);
    for part in [
        "trusty-memory-admin palace",
        "Backup",
        "my-palace",
        "snap-1",
    ] {
        assert!(prompt.contains(part), "{part} not in {prompt}");
    }
    let auth = FakeAuth::new(PresenceOutcome::Granted);
    run_present(command, &auth, |_| async { Ok(()) })
        .await
        .expect("granted");
    assert_eq!(*auth.prompts.borrow(), [prompt]);
    let doctor = presence_prompt(&parse(&["doctor"]));
    assert_eq!(doctor, "run trusty-memory-admin doctor with Doctor");
}

/// The seam's temp root, computed by the tests' own copy of the rule.
#[cfg(all(feature = "admin-presence-fake", debug_assertions))]
#[path = "../../tests/admin_presence_support/mod.rs"]
mod support;

/// The test seam's answer to `TRUSTY_MEMORY_ADMIN_TEST_PRESENCE=value` with
/// the data-dir override `root` (`None` unsets it); `None` is the real prompt.
#[cfg(all(feature = "admin-presence-fake", debug_assertions))]
fn seam_answer(value: &str, root: Option<&std::path::Path>) -> Option<PresenceOutcome> {
    seam_answer_with(value, root.map(std::path::Path::as_os_str), None, None)
}

/// [`seam_answer`] with any override value, and with `TMPDIR` and the
/// working directory set to `tmpdir` and `cwd` during the call when given.
#[cfg(all(feature = "admin-presence-fake", debug_assertions))]
fn seam_answer_with(
    value: &str,
    root: Option<&std::ffi::OsStr>,
    tmpdir: Option<&std::path::Path>,
    cwd: Option<&std::path::Path>,
) -> Option<PresenceOutcome> {
    const VAR: &str = "TRUSTY_MEMORY_ADMIN_TEST_PRESENCE";
    const ROOT: &str = trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV;
    const TMP: &str = "TMPDIR";
    let _env = crate::env_test_lock::env_test_lock().blocking_lock();
    let saved = [VAR, ROOT, TMP].map(|k| (k, std::env::var_os(k)));
    let saved_cwd = std::env::current_dir().expect("cwd");
    // SAFETY: the crate's env lock is held, so no other lib test reads or
    // writes the environment meanwhile.
    unsafe {
        std::env::set_var(VAR, value);
        match root {
            Some(root) => std::env::set_var(ROOT, root),
            None => std::env::remove_var(ROOT),
        }
        if let Some(tmpdir) = tmpdir {
            std::env::set_var(TMP, tmpdir);
        }
    }
    if let Some(cwd) = cwd {
        std::env::set_current_dir(cwd).expect("chdir");
    }
    let answer = super::test_seam::from_env().map(|auth| auth.authenticate("t"));
    std::env::set_current_dir(&saved_cwd).expect("restore cwd");
    // SAFETY: as above.
    unsafe {
        for (key, value) in saved {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
    answer
}

/// Why: #14843 critic HIGH — `std::env::temp_dir()` follows the caller's
/// `TMPDIR`, so `TMPDIR=$HOME/Library` with the override at
/// `$HOME/Library/Application Support` reached the real store. The seam's
/// root must not move with `TMPDIR`.
/// What: `TMPDIR` is the crate's `src`, a parent of the override
/// `src/commands`, and neither lies under the seam root.
/// Test: itself. Red at cfb9416538, where the seam read `temp_dir()` and
/// granted.
#[cfg(all(feature = "admin-presence-fake", debug_assertions))]
#[test]
fn the_seam_ignores_tmpdir() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let over = src.join("commands");
    assert_eq!(
        seam_answer_with("granted", Some(over.as_os_str()), Some(&src), None),
        None
    );
}

/// Why: #14843 critic HIGH — `cargo test` leaves the debug admin binary in a
/// shared target directory, where a detached worker could run it against
/// the real palaces. `granted` must hold only for a data dir inside the temp
/// directory; anything else falls back to the real prompt (`None`).
/// `declined` and `unavailable` refuse anywhere.
/// Test: itself. Red at c909ab1ee8, where `granted` held for any data dir
/// (the no-override assertion fails first).
#[cfg(all(feature = "admin-presence-fake", debug_assertions))]
#[test]
fn the_seam_grants_only_for_a_data_dir_inside_temp() {
    let temp = support::seam_root();
    let inside = support::tempdir().expect("tempdir");
    let outside = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let missing = inside.path().join("missing");
    assert_eq!(seam_answer("granted", None), None, "no override");
    assert_eq!(seam_answer("granted", Some(outside)), None, "outside temp");
    assert_eq!(
        seam_answer("granted", Some(&missing)),
        None,
        "cannot be canonicalized"
    );
    assert_eq!(seam_answer("granted", Some(&temp)), None, "temp itself");
    assert_eq!(
        seam_answer("granted", Some(inside.path())),
        Some(PresenceOutcome::Granted)
    );
    assert!(matches!(
        seam_answer("declined", Some(outside)),
        Some(PresenceOutcome::Declined(_))
    ));
    assert!(matches!(
        seam_answer("unavailable", None),
        Some(PresenceOutcome::Unavailable(_))
    ));
}

/// Why: #14843 critic HIGH — a symlink inside temp that points outside it
/// must not grant, whether it is the override itself or the `trusty-memory`
/// data dir under it.
/// Test: itself. Red at c909ab1ee8 on the first assertion.
#[cfg(all(feature = "admin-presence-fake", debug_assertions, unix))]
#[test]
fn a_symlink_out_of_temp_does_not_grant() {
    let outside = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = support::tempdir().expect("tempdir");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(outside, &link).expect("symlink");
    assert_eq!(seam_answer("granted", Some(&link)), None, "override link");

    let root = support::tempdir().expect("tempdir");
    std::os::unix::fs::symlink(outside, root.path().join("trusty-memory")).expect("symlink");
    assert_eq!(
        seam_answer("granted", Some(root.path())),
        None,
        "data-dir link"
    );
}

/// Why: #14843 critic HIGH — the resolver treats a whitespace-only override
/// as unset and opens the real store, so the seam must not grant for it.
/// What: the override is `" "`, the working directory is a temp dir under
/// the seam root, and a `" "` directory exists there.
/// Test: itself. Red at bd4a4231ff, where the seam canonicalized `" "`
/// against the working directory and granted.
#[cfg(all(feature = "admin-presence-fake", debug_assertions))]
#[test]
fn a_blank_override_does_not_grant() {
    let cwd = support::tempdir().expect("tempdir");
    std::fs::create_dir(cwd.path().join(" ")).expect("blank dir");
    let answer = seam_answer_with(
        "granted",
        Some(std::ffi::OsStr::new(" ")),
        None,
        Some(cwd.path()),
    );
    assert_eq!(answer, None);
}

/// Why: #14843 critic HIGH — the resolver reads the override with
/// `env::var`, so a non-UTF-8 value falls back to the real store; the seam
/// must not grant for it.
/// What: an absolute override inside the seam root whose last component is
/// not UTF-8, and which exists. Linux only: APFS refuses a non-UTF-8 name.
/// Test: itself. Red at bd4a4231ff, where the seam read `var_os` and
/// granted.
#[cfg(all(feature = "admin-presence-fake", debug_assertions, target_os = "linux"))]
#[test]
fn a_non_utf8_override_does_not_grant() {
    use std::os::unix::ffi::OsStrExt;
    let dir = support::tempdir().expect("tempdir");
    let name = std::ffi::OsStr::from_bytes(b"bad-\xff");
    let over = dir.path().join(name);
    std::fs::create_dir(&over).expect("non-UTF-8 dir");
    let answer = seam_answer_with("granted", Some(over.as_os_str()), None, None);
    assert_eq!(answer, None);
}
