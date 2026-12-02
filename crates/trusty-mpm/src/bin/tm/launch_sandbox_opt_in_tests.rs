//! `tm launch`'s sandbox opt-in refusal (#12501), split out so `tests.rs`
//! stays under the test SLOC cap.
//!
//! Test: `an_opted_in_launch_without_claude_config_dir_is_refused_first_12501`.

use trusty_mpm::core::claude_sandbox::SandboxEnv;

/// #12501: `tm launch` with `TM_CLAUDE_SANDBOX=1` and no `CLAUDE_CONFIG_DIR`
/// refuses naming the variable before it touches the daemon or the project;
/// with a config dir, or without the opt-in, it goes on to the daemon probe.
/// Hermetic: the env is injected (no process env write, #5544), with a temp
/// home and project and a daemon URL nothing listens on.
#[tokio::test]
async fn an_opted_in_launch_without_claude_config_dir_is_refused_first_12501() {
    let root = tempfile::TempDir::new().expect("tempdir");
    let (home, project) = (root.path().join("home"), root.path().join("project"));
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::create_dir_all(&project).expect("mkdir project");
    let config = root.path().join("claude-config");
    for (opted_in, config_dir, refused) in [
        (true, None, true),
        (true, Some(config.clone()), false),
        (false, None, false),
    ] {
        let case = format!("opted_in={opted_in} config_dir={config_dir:?}");
        let sandbox = SandboxEnv {
            opted_in,
            config_dir,
        };
        let err = crate::commands::launch::launch_in(
            &sandbox,
            &reqwest::Client::new(),
            "http://127.0.0.1:1",
            Some(project.to_string_lossy().into_owned()),
            None,
            false,
            crate::commands::managed_workspace::LaunchDir::OperatorCwd,
            Some(&home),
            false,
            crate::commands::launch_handoff::Handoff::Attach,
        )
        .await
        .expect_err("refused, or stopped at the unreachable daemon");
        let text = format!("{err:#}");
        assert_eq!(
            text.contains("`CLAUDE_CONFIG_DIR` is unset"),
            refused,
            "{case}: {text}"
        );
        assert_eq!(
            text.contains("cannot be reached"),
            !refused,
            "{case}: {text}"
        );
    }
    let untouched = |dir: &std::path::Path| std::fs::read_dir(dir).expect("ls").count() == 0;
    assert!(untouched(&project), "project untouched");
    assert!(untouched(&home), "home untouched");
}
