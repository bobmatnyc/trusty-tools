//! `tm session delete <id> --project-dir [--dry-run]` (#10992).
//!
//! Why: owner ruling D8b — "delete = dry run + typed confirm + Touch ID". The
//! presence prompt can only reach the user from their own terminal, the way
//! `tm presence local` and `tm fleet bind` prompt today, so the delete runs in
//! this process; the daemon supplies the session list, and no HTTP route can
//! remove a directory.
//! What: [`run`] reads the session and the list from the daemon, the managed
//! workspace root and every Architect directory (`protected_architect_dirs`;
//! a config that exists but cannot be read refuses the delete), and
//! hands them to `project_dir_delete::run_dir_delete` on a blocking thread,
//! with [`DaemonSessions`] to read the list again after the prompt (#11238).
//! Every run shows the plan first; a real run then reads the typed directory
//! name (`--yes` does not skip it) and asks `LocalAuthenticator` for presence.
//! After the directory is gone the record is marked deleted through the
//! existing `tm session delete` path.
//! Test: the guards in `session_manager/project_dir_delete_tests.rs`; the
//! flags by `cli_parses_session_delete_project_dir`; the always-typed name by
//! `yes_without_the_typed_name_keeps_the_directory_10992`; the view by
//! `render_names_the_directory_and_root` below.

use std::io::{BufRead, Write as _};

use anyhow::Context as _;
use trusty_mpm::client::DaemonClient;
use trusty_mpm::core::architect_store::protected_architect_dirs;
use trusty_mpm::core::presence_local::{Authenticator, LocalAuthenticator};
use trusty_mpm::core::trusty_tools_config::{TrustyToolsConfig, try_workspace_root};
use trusty_mpm::session_manager::project_dir_delete::{
    Confirmation, DirDeleteInput, DirDeleteOptions, DirDeletePlan, DirProbes, DirSession, OsProbes,
    SessionSource, run_dir_delete,
};

/// The daemon's session list, as `run` reads it (#11238).
async fn list_sessions(daemon: &DaemonClient) -> anyhow::Result<Vec<DirSession>> {
    Ok(daemon
        .list_managed_sessions()
        .await
        .context("listing sessions")?
        .iter()
        .map(DirSession::from_summary)
        .collect())
}

/// The post-prompt re-read: [`list_sessions`] from the blocking thread.
///
/// Why: the session guards must see sessions spawned while the prompt was
/// open (#11238). What: blocks on the runtime `run` was called on; any
/// daemon, HTTP or parse error becomes `Err`, which refuses the delete.
/// Test: `a_failed_session_reread_refuses_the_delete` (the library side).
struct DaemonSessions {
    daemon: DaemonClient,
    handle: tokio::runtime::Handle,
}

impl SessionSource for DaemonSessions {
    fn sessions(&self) -> Result<Vec<DirSession>, String> {
        self.handle
            .block_on(list_sessions(&self.daemon))
            .map_err(|e| format!("{e:#}"))
    }
}

/// Run `tm session delete <id> --project-dir`.
pub(crate) async fn run(
    daemon: &DaemonClient,
    id: String,
    dry_run: bool,
    yes: bool,
) -> anyhow::Result<()> {
    let target = daemon
        .get_managed_session(&id)
        .await
        .with_context(|| format!("session {id}"))?;
    let mut sessions = list_sessions(daemon).await?;
    if !sessions.iter().any(|s| s.id == target.id) {
        sessions.push(DirSession::from_summary(&target));
    }
    // #11821: a broken install.toml refuses the delete (df-D1t).
    let root = delete_root(try_workspace_root(&TrustyToolsConfig::load()))?;
    // #10992 critic HIGH: strict config read plus `ARCHITECT_PROJECT_DIR`;
    // a guard that cannot get its input refuses.
    let env = |name: &str| std::env::var(name).ok();
    let architect_dirs = protected_architect_dirs(&env, dirs::home_dir().as_deref())
        .map_err(|e| anyhow::anyhow!("refusing to delete a project directory: {e}"))?;
    let session_id = target.id.clone();
    let recheck = DaemonSessions {
        daemon: daemon.clone(),
        handle: tokio::runtime::Handle::current(),
    };
    let report = tokio::task::spawn_blocking(move || {
        let input = DirDeleteInput {
            session_id: &session_id,
            sessions: &sessions,
            root: &root,
            architect_dirs: &architect_dirs,
            recheck: &recheck,
        };
        delete_blocking(
            input,
            dry_run,
            yes,
            &mut std::io::stdin().lock(),
            &LocalAuthenticator,
            &OsProbes,
        )
    })
    .await
    .context("delete task")??;
    if report.dry_run {
        for line in render(&report.plan, true) {
            println!("{line}");
        }
        println!("dry run: nothing was deleted");
        return Ok(());
    }
    println!("deleted {}", report.plan.dir.display());
    // #10992: the directory is gone; mark the record as `tm session delete` does.
    crate::commands::delete::session_delete(daemon, target.id.clone(), false)
        .await
        .with_context(|| {
            format!(
                "{} was deleted, but session {} was not marked deleted",
                report.plan.dir.display(),
                target.id
            )
        })
}

/// The workspace root the delete guards, or the refusal (#11821 df-D1t).
///
/// Test: `a_broken_install_file_refuses_the_delete`.
fn delete_root(
    resolved: Result<std::path::PathBuf, trusty_common::install_paths::InstallPathsError>,
) -> anyhow::Result<std::path::PathBuf> {
    resolved.map_err(|e| anyhow::anyhow!("refusing to delete a project directory: {e}"))
}

/// The blocking body: guards, prompt, presence, removal.
///
/// What: `yes` only prints that the name is still asked; `stdin`, `auth` and
/// `probes` are injectable for tests.
/// Test: `yes_without_the_typed_name_keeps_the_directory_10992`.
fn delete_blocking(
    input: DirDeleteInput<'_>,
    dry_run: bool,
    yes: bool,
    stdin: &mut dyn BufRead,
    auth: &dyn Authenticator,
    probes: &dyn DirProbes,
) -> anyhow::Result<trusty_mpm::session_manager::project_dir_delete::DirDeleteReport> {
    let mut confirm = |plan: &DirDeletePlan| {
        for line in render(plan, false) {
            println!("{line}");
        }
        // #10992: owner ruling Db4, always type the name; `--yes` skips nothing.
        if yes {
            println!("--yes does not skip the directory name");
        }
        print!(
            "Type the directory name '{}' to delete it: ",
            plan.confirm_name
        );
        let _ = std::io::stdout().flush();
        let mut typed = String::new();
        // #10992: an unreadable stdin types nothing, which never matches.
        let _ = stdin.read_line(&mut typed);
        Confirmation::Typed(typed)
    };
    Ok(run_dir_delete(
        input,
        DirDeleteOptions { dry_run },
        &mut confirm,
        auth,
        probes,
    )?)
}

/// The plan, as the dry run and the real run both show it.
fn render(plan: &DirDeletePlan, dry_run: bool) -> Vec<String> {
    let verb = if dry_run {
        "would delete"
    } else {
        "will delete"
    };
    vec![
        format!("{verb} {}", plan.dir.display()),
        format!("  session {}", plan.session_id),
        format!("  inside  {}", plan.root.display()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Command, SessionAction};
    use clap::Parser as _;
    use std::path::Path;
    use trusty_common::install_paths::TOOLS_DIR_NAME;
    use trusty_mpm::core::presence_local::PresenceOutcome;
    use trusty_mpm::session_manager::SessionKind;
    use trusty_mpm::session_manager::project_dir_delete::DirDeleteError;

    #[test]
    fn cli_parses_session_delete_project_dir() {
        // #10992: `--project-dir` opts in; `--dry-run`/`--yes` need it; `--force`
        // (the record-only running bypass) cannot be combined with it.
        let cli = Cli::try_parse_from([
            "trusty-mpm",
            "session",
            "delete",
            "abc",
            "--project-dir",
            "--dry-run",
        ])
        .unwrap();
        match cli.command.unwrap() {
            Command::Session {
                action:
                    SessionAction::Delete {
                        project_dir,
                        dry_run,
                        yes,
                        force,
                        ..
                    },
            } => {
                assert!(project_dir && dry_run && !yes && !force);
            }
            other => panic!("expected session delete, got {other:?}"),
        }
        let plain = Cli::try_parse_from(["trusty-mpm", "session", "delete", "abc"]).unwrap();
        match plain.command.unwrap() {
            Command::Session {
                action: SessionAction::Delete { project_dir, .. },
            } => assert!(!project_dir, "the directory is never removed by default"),
            other => panic!("expected session delete, got {other:?}"),
        }
        for args in [
            &["trusty-mpm", "session", "delete", "abc", "--dry-run"][..],
            &["trusty-mpm", "session", "delete", "abc", "--yes"][..],
            &[
                "trusty-mpm",
                "session",
                "delete",
                "abc",
                "--project-dir",
                "--force",
            ][..],
        ] {
            assert!(
                Cli::try_parse_from(args).is_err(),
                "{args:?} must not parse"
            );
        }
    }

    /// #11821 df-D1t: a broken `install.toml` refuses, naming the file and key.
    #[test]
    fn a_broken_install_file_refuses_the_delete() {
        let home = tempfile::tempdir().expect("scratch home");
        let tools = home.path().join(TOOLS_DIR_NAME);
        std::fs::create_dir_all(&tools).expect("mkdir .trusty-tools");
        std::fs::write(tools.join("install.toml"), "bogus = 1\n").expect("write install.toml");
        let broken = trusty_common::install_paths::read_install_file(home.path())
            .expect_err("an unknown key is refused");

        let err = super::delete_root(Err(broken)).expect_err("the delete must refuse");
        let text = err.to_string();
        assert!(
            text.starts_with("refusing to delete a project directory")
                && text.contains("install.toml")
                && text.contains("bogus"),
            "got: {text}"
        );
        assert_eq!(
            super::delete_root(Ok("/w".into())).expect("a resolved root passes"),
            std::path::PathBuf::from("/w")
        );
    }

    /// Presence that always grants, so only the typed name can refuse.
    struct Granted;
    impl Authenticator for Granted {
        fn authenticate(&self, _reason: &str) -> PresenceOutcome {
            PresenceOutcome::Granted
        }
    }

    /// Probes that find no unsaved work and no process.
    struct Clean;
    impl DirProbes for Clean {
        fn dirt(&self, _dir: &Path, _task: Option<&str>) -> Option<String> {
            None
        }
        fn live_process(&self, _dir: &Path) -> Option<String> {
            None
        }
    }

    /// The post-prompt re-read, answering an unchanged list.
    struct Unchanged(Vec<DirSession>);
    impl SessionSource for Unchanged {
        fn sessions(&self) -> Result<Vec<DirSession>, String> {
            Ok(self.0.clone())
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=CI", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "maintenance.auto=false"])
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// #10992 (owner ruling Db4): `--yes` parses but never stands in for the
    /// typed name. The last step types the name, so the refusals before it are
    /// the name check's and not another guard's.
    #[test]
    fn yes_without_the_typed_name_keeps_the_directory_10992() {
        let cli = Cli::try_parse_from([
            "trusty-mpm",
            "session",
            "delete",
            "s1",
            "--project-dir",
            "--yes",
        ])
        .expect("`--yes` still parses");
        let Some(Command::Session {
            action: SessionAction::Delete { dry_run, yes, .. },
        }) = cli.command
        else {
            panic!("expected session delete");
        };
        assert!(yes && !dry_run);

        let tmp = tempfile::tempdir().expect("scratch root");
        let root = tmp.path().join("repos");
        let repo = root.join("owner").join("widget");
        std::fs::create_dir_all(&repo).expect("mkdir repo");
        git(&repo, &["init", "--initial-branch=main"]);
        std::fs::write(repo.join("README.md"), "base\n").expect("write README");
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "base"]);
        // A remote-tracking ref at HEAD: nothing counts as unpushed.
        git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);

        let sessions = vec![DirSession {
            id: "s1".into(),
            name: "tm-s1".into(),
            kind: Some(SessionKind::Ordinary),
            states: vec!["stopped".into()],
            workspace: Some(repo.clone()),
            ..DirSession::default()
        }];
        let recheck = Unchanged(sessions.clone());
        let delete = |mut stdin: &[u8]| {
            let input = DirDeleteInput {
                session_id: "s1",
                sessions: &sessions,
                root: &root,
                architect_dirs: &[],
                recheck: &recheck,
            };
            delete_blocking(input, dry_run, yes, &mut stdin, &Granted, &Clean)
        };
        // Closed stdin, an empty line, a wrong name.
        for typed in ["", "\n", "gadget\n"] {
            let result = delete(typed.as_bytes());
            assert!(
                repo.join("README.md").exists(),
                "--yes with {typed:?} typed deleted the directory"
            );
            let err = result.expect_err("--yes with no matching name must refuse");
            assert!(
                matches!(
                    err.downcast_ref::<DirDeleteError>(),
                    Some(DirDeleteError::NotConfirmed { .. })
                ),
                "{typed:?}: {err:#}"
            );
        }
        let report = delete(b"widget\n").expect("the typed name deletes");
        assert!(report.removed && !repo.exists());
    }

    #[test]
    fn render_names_the_directory_and_root() {
        let plan = DirDeletePlan {
            session_id: "s1".into(),
            dir: "/w/acme/widget".into(),
            root: "/w".into(),
            confirm_name: "widget".into(),
            task: None,
        };
        let lines = render(&plan, true);
        assert_eq!(lines[0], "would delete /w/acme/widget");
        assert!(lines.iter().any(|l| l.contains("session s1")));
        assert_eq!(render(&plan, false)[0], "will delete /w/acme/widget");
    }
}
