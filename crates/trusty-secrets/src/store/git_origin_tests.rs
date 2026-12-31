//! Which git settings a checkout's `origin` is read from.
//!
//! Each test runs itself again in a child process whose `PATH` starts with a
//! `git` wrapper. The wrapper sets `GIT_CONFIG_GLOBAL` and `GIT_CONFIG_SYSTEM`
//! to files in the test's temp directory, so the host's own global and system
//! settings are neither read nor changed, and no test changes its own
//! environment.
//!
//! Test: itself.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

use super::ScopeSet;
use super::git_checkout_tests::git;
use crate::api::SecretsError;

/// Names the child's fixture directory; unset in the parent.
const FIXTURE: &str = "TRUSTY_SECRETS_TEST_GIT_FIXTURE";
const WEB: &str = "https://github.com/Acme/Web.git";

/// Run `body` in a child process of this test binary, where `git` is the
/// wrapper. `module` is the caller's `module_path!()` and `name` its own name.
///
/// The wrapper acts on `<fixture>/match` and `<fixture>/exit`, see
/// [`answer_with`]; otherwise it runs the real `git`.
pub(crate) fn with_own_git_settings(module: &str, name: &str, body: impl FnOnce(&Path)) {
    if let Some(fixture) = std::env::var_os(FIXTURE) {
        return body(Path::new(&fixture));
    }
    let tmp = TempDir::new().unwrap();
    let fixture = tmp.path().canonicalize().unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let real = std::env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .expect("git on PATH");
    let bin = fixture.join("bin");
    std::fs::create_dir(&bin).unwrap();
    for settings in ["global", "system"] {
        std::fs::write(fixture.join(settings), "").unwrap();
    }
    let dir = fixture.display();
    let wrapper = format!(
        "#!/bin/sh\n\
         if [ -f '{dir}/match' ]; then\n\
         case \"$*\" in *\"$(/bin/cat '{dir}/match')\"*)\n\
         code=$(/bin/cat '{dir}/exit')\n\
         [ \"$code\" = signal ] && kill -9 $$\n\
         [ \"$code\" = last ] || exit \"$code\"\n\
         /bin/rm '{dir}/bin/git';;\n\
         esac\n\
         fi\n\
         export GIT_CONFIG_GLOBAL='{dir}/global' GIT_CONFIG_SYSTEM='{dir}/system'\n\
         exec '{}' \"$@\"\n",
        real.display()
    );
    std::fs::write(bin.join("git"), wrapper).unwrap();
    std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let paths = std::iter::once(bin).chain(std::env::split_paths(&path));
    run_again(
        module,
        name,
        &fixture,
        &std::env::join_paths(paths).unwrap(),
    );
}

/// Run the test `name` of `module` in a child process with `path` as `PATH`.
fn run_again(module: &str, name: &str, fixture: &Path, path: &OsStr) {
    let (_, module) = module.split_once("::").unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg(format!("{module}::{name}"))
        .env("PATH", path)
        .env(FIXTURE, fixture)
        .env_remove("GIT_CONFIG_NOSYSTEM")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Make the wrapper end with `code` when its arguments contain `call`.
///
/// `signal` ends it by a signal. `last` runs the real `git` and removes the
/// wrapper, so no later call finds it.
pub(crate) fn answer_with(fixture: &Path, call: &str, code: &str) {
    std::fs::write(fixture.join("exit"), code).unwrap();
    std::fs::write(fixture.join("match"), call).unwrap();
}

/// A new repository at `<fixture>/<name>` with one commit and no remote.
fn repository(fixture: &Path, name: &str) -> PathBuf {
    let dir = fixture.join(name);
    std::fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "first"]);
    dir
}

/// A settings file that sets `origin` to `url`.
fn origin_settings(url: &str) -> String {
    format!("[remote \"origin\"]\n\turl = {url}\n")
}

/// The project vault `dir` resolves to, or the reason it has none.
fn vault_of(dir: &Path) -> Result<String, &'static str> {
    match ScopeSet::derive(dir, None, None) {
        Ok(scopes) => Ok(scopes.project().as_str().to_owned()),
        Err(SecretsError::ScopeUndetermined { reason, .. }) => Err(reason),
        Err(e) => panic!("{e:?}"),
    }
}

/// Why: `origin` is a setting of the checkout. A checkout without one uses
/// its `trusty.secrets.repo`, and with neither it has no scope, whatever the
/// global and system settings hold.
/// Test: itself.
#[test]
fn the_origin_is_the_checkouts_own_setting() {
    with_own_git_settings(
        module_path!(),
        "the_origin_is_the_checkouts_own_setting",
        |fixture| {
            let declared = repository(fixture, "declared");
            git(
                &declared,
                &["config", "--local", "trusty.secrets.repo", "Acme/Architect"],
            );
            let plain = repository(fixture, "plain");
            let cloned = repository(fixture, "cloned");
            git(&cloned, &["remote", "add", "origin", WEB]);
            for settings in ["global", "system"] {
                let file = fixture.join(settings);
                std::fs::write(&file, origin_settings("https://github.com/Else/Where.git"))
                    .unwrap();
                let vault = vault_of(&declared);
                assert_eq!(vault.as_deref(), Ok("trusty/acme/architect"), "{settings}");
                let reason = vault_of(&plain).expect_err(settings);
                assert!(reason.contains("no `origin` git remote"), "{reason}");
                let vault = vault_of(&cloned);
                assert_eq!(vault.as_deref(), Ok("trusty/acme/web"), "{settings}");
                std::fs::write(&file, "").unwrap();
            }
        },
    );
}

/// Why: a file the checkout's settings include and a linked worktree's own
/// `config.worktree` are the checkout's settings. `url.<base>.insteadOf` does
/// not change the stored origin.
/// Test: itself.
#[test]
fn an_origin_from_an_include_or_a_worktree_setting_is_read() {
    let name = "an_origin_from_an_include_or_a_worktree_setting_is_read";
    with_own_git_settings(module_path!(), name, |fixture| {
        let included = repository(fixture, "included");
        let file = fixture.join("included-settings");
        std::fs::write(&file, origin_settings(WEB)).unwrap();
        git(
            &included,
            &["config", "include.path", file.to_str().unwrap()],
        );
        assert_eq!(vault_of(&included).as_deref(), Ok("trusty/acme/web"));

        let main = repository(fixture, "main");
        git(&main, &["remote", "add", "origin", WEB]);
        let tree = fixture.join("tree");
        git(&main, &["worktree", "add", "-q", tree.to_str().unwrap()]);
        assert_eq!(vault_of(&tree).as_deref(), Ok("trusty/acme/web"));
        git(&main, &["config", "extensions.worktreeConfig", "true"]);
        let own = "https://github.com/Acme/Tree.git";
        git(&tree, &["config", "--worktree", "remote.origin.url", own]);
        assert_eq!(vault_of(&tree).as_deref(), Ok("trusty/acme/tree"));
        assert_eq!(vault_of(&main).as_deref(), Ok("trusty/acme/web"));

        std::fs::write(
            fixture.join("global"),
            "[url \"https://github.com/Else/\"]\n\tinsteadOf = https://github.com/Acme/\n",
        )
        .unwrap();
        assert_eq!(vault_of(&main).as_deref(), Ok("trusty/acme/web"));
    });
}

/// Why: only git's "key not set" means that a checkout has no `origin`. Any
/// other failed call ends the resolution with an error, and the checkout's
/// `trusty.secrets.repo` is not used in its place.
/// Test: itself.
#[test]
fn a_git_call_that_fails_is_an_error() {
    with_own_git_settings(
        module_path!(),
        "a_git_call_that_fails_is_an_error",
        |fixture| {
            let dir = repository(fixture, "both");
            git(&dir, &["remote", "add", "origin", WEB]);
            git(
                &dir,
                &["config", "--local", "trusty.secrets.repo", "Acme/Architect"],
            );
            let fail = |call: &str, code: &str| answer_with(fixture, call, code);
            for code in ["2", "3", "128", "129", "signal"] {
                fail("remote.origin.url", code);
                let reason = vault_of(&dir).expect_err(code);
                assert!(reason.contains("git did not answer"), "{code}: {reason}");
                fail("--show-toplevel", code);
                let reason = vault_of(&dir).expect_err(code);
                assert!(reason.contains("not inside"), "{code}: {reason}");
            }
            std::fs::remove_file(fixture.join("match")).unwrap();
            assert_eq!(vault_of(&dir).as_deref(), Ok("trusty/acme/web"));

            // An `origin` that is set and empty is not an absent one.
            git(&dir, &["config", "remote.origin.url", ""]);
            let reason = vault_of(&dir).unwrap_err();
            assert!(reason.contains("is empty"), "{reason}");

            git(&dir, &["remote", "remove", "origin"]);
            assert_eq!(vault_of(&dir).as_deref(), Ok("trusty/acme/architect"));
            fail("trusty.secrets.repo", "128");
            let reason = vault_of(&dir).unwrap_err();
            assert!(reason.contains("git did not answer"), "{reason}");
        },
    );
}

/// Why: a `git` that does not start gives no answer, so the resolution ends
/// with an error at the first call and at a later one.
/// What: two more child processes, whose `PATH` is one directory: an empty
/// one, and the wrapper's, which holds no `git` after the first call.
/// Test: itself.
#[test]
fn a_git_that_does_not_start_is_an_error() {
    let name = "a_git_that_does_not_start_is_an_error";
    with_own_git_settings(module_path!(), name, |fixture| {
        let (empty, bin) = (fixture.join("empty"), fixture.join("bin"));
        let path = std::env::var_os("PATH").unwrap();
        if path == empty {
            let reason = vault_of(&fixture.join("both")).unwrap_err();
            assert!(reason.contains("not inside"), "{reason}");
        } else if path == bin {
            answer_with(fixture, "--show-toplevel", "last");
            let reason = vault_of(&fixture.join("both")).unwrap_err();
            assert!(!bin.join("git").exists(), "the first call was answered");
            assert!(reason.contains("git did not answer"), "{reason}");
        } else {
            let dir = repository(fixture, "both");
            git(&dir, &["remote", "add", "origin", WEB]);
            git(
                &dir,
                &["config", "--local", "trusty.secrets.repo", "Acme/Architect"],
            );
            assert_eq!(vault_of(&dir).as_deref(), Ok("trusty/acme/web"));
            std::fs::create_dir(&empty).unwrap();
            run_again(module_path!(), name, fixture, empty.as_os_str());
            run_again(module_path!(), name, fixture, bin.as_os_str());
        }
    });
}
