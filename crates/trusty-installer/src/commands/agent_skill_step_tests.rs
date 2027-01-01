//! Tests for the `tctl install` agent and skill deploy (#12488). The content
//! step's `FakeRunner` stands in for `tm`, so no test deploys anything.

use super::*;
use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};

/// With trusty-mpm not placed, nothing runs.
#[test]
fn no_agent_skill_deploy_without_trusty_mpm_12488() {
    let runner = FakeRunner::succeeding();
    let placed = vec![(
        "trusty-search".to_owned(),
        PathBuf::from("/x/trusty-search"),
    )];
    assert_eq!(run_after_content(&placed, None, &runner, true), None);
    assert!(runner.calls().is_empty());
}

/// A `tm` that cannot be started is a failed step naming `tm install`.
#[test]
fn an_unstartable_tm_is_a_failed_deploy_12488() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::answering(|| Err(std::io::Error::other("no such file")));
    let outcome =
        run_after_content(&placed_with_mpm(dir.path()), None, &runner, true).expect("the step ran");
    assert!(!outcome.ok);
    assert!(outcome.detail.contains("could not run"), "{outcome:?}");
    assert!(outcome.detail.contains("run `tm install`"), "{outcome:?}");
}

/// #12488: `tm install` runs with the MCP auto-setup skipped, and the content
/// update before it does not carry the variable.
#[test]
fn the_deploy_runs_tm_install_with_auto_setup_skipped_12488() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::succeeding();
    let outcome =
        run_after_content(&placed_with_mpm(dir.path()), None, &runner, true).expect("the step ran");
    assert!(outcome.ok, "{outcome:?}");
    assert_eq!(runner.calls()[0].1, ["install"]);
    assert_eq!(
        runner.envs(),
        vec![vec![("TM_SKIP_MCP_AUTO_SETUP".to_owned(), "1".to_owned())]]
    );
    assert!(
        outcome.command.starts_with("TM_SKIP_MCP_AUTO_SETUP=1 "),
        "{outcome:?}"
    );
    assert!(
        std::env::var_os("TM_SKIP_MCP_AUTO_SETUP").is_none(),
        "tctl's own environment is untouched"
    );
}

/// #12488: the opt-in line names the exact command that runs tm's auto-setup.
#[test]
fn the_browser_opt_in_line_names_tm_install_12488() {
    let line = browser_opt_in_line(std::path::Path::new("/bin/dir/tm"));
    assert!(line.starts_with("browser MCP: "), "{line}");
    // #13504: the opt-in flag follows `install`.
    assert!(
        line.contains("run `/bin/dir/tm install --install-mcp-servers`"),
        "{line}"
    );
    assert!(!line.contains("TM_SKIP_MCP_AUTO_SETUP"), "{line}");
}

/// #13504: a bare `tm install` no longer builds the browser, so the opt-in
/// line names the flag that does.
#[test]
fn the_browser_opt_in_line_names_the_install_mcp_servers_flag_13504() {
    let line = browser_opt_in_line(std::path::Path::new("bin/tm"));
    assert!(
        line.contains("run `bin/tm install --install-mcp-servers`"),
        "{line}"
    );
}

/// #13675: tctl places trusty-browser, so the opt-in no longer reads as a
/// source build.
#[test]
fn the_browser_opt_in_line_says_tctl_places_the_binary_13675() {
    let line = browser_opt_in_line(std::path::Path::new("bin/tm"));
    assert!(line.contains("server tctl installs"), "{line}");
    assert!(
        !line.contains("that builds trusty-browser from source"),
        "{line}"
    );
}

/// #14847: an earlier opt-in may have registered the browser, so the line says
/// what this run did, not that the browser is absent.
#[test]
fn the_browser_opt_in_line_claims_nothing_about_an_existing_entry_14847() {
    let line = browser_opt_in_line(std::path::Path::new("bin/tm"));
    assert!(line.starts_with("browser MCP: not changed"), "{line}");
    assert!(!line.contains("not set up"), "{line}");
}

/// The default `run_env` refuses rather than dropping the environment.
#[test]
fn a_runner_without_env_support_refuses_to_run_with_env_12488() {
    struct Plain;
    impl CommandRunner for Plain {
        fn run(
            &self,
            _: &Path,
            _: &[&str],
        ) -> std::io::Result<crate::commands::content_step::RunOutput> {
            panic!("must not run without the environment")
        }
    }
    let err = Plain
        .run_env(Path::new("tm"), &["install"], &DEPLOY_ENV)
        .expect_err("refused");
    assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
}

/// #12488 review: a `tm install` killed at the deadline is a failed step that
/// names `tm install`, not "could not run".
#[test]
fn a_deploy_past_its_deadline_names_tm_install_12488() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::answering(|| {
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "did not exit within 300s and was killed",
        ))
    });
    let outcome =
        run_after_content(&placed_with_mpm(dir.path()), None, &runner, true).expect("the step ran");
    assert!(!outcome.ok);
    assert!(
        outcome.detail.contains("did not exit within"),
        "{outcome:?}"
    );
    assert!(!outcome.detail.contains("could not run"), "{outcome:?}");
    assert!(outcome.detail.contains("run `tm install`"), "{outcome:?}");
}
