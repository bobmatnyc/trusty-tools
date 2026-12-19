//! Clap-surface tests for the `tcode` binary (#8031).
//!
//! Why: the flag-to-field mapping in `main.rs` is the one link in the
//! `--no-delegate` chain that no library test can reach — `Command::RunTask`'s
//! fields are only produced by clap. A flag that parses into the wrong field,
//! or defaults the wrong way, would otherwise ship silently.
//! What: parses argv through the real `Cli` derive and asserts the parsed
//! variant's fields. No process is spawned and no daemon is contacted.
//! Test: this module is itself the test surface.

use clap::Parser;

use super::{Cli, Command};

/// Parse argv through the real `Cli` and return the `RunTask` variant's
/// `no_delegate` field.
fn no_delegate_of(argv: &[&str]) -> bool {
    let cli = Cli::try_parse_from(argv).expect("argv must parse");
    match cli.command {
        Command::RunTask { no_delegate, .. } => no_delegate,
        other => panic!("expected RunTask, got {:?}", std::mem::discriminant(&other)),
    }
}

/// `--no-delegate` sets the flag; omitting it leaves the pre-#8031 default.
///
/// Why: the issue's closure command is `tcode run-task engineer --no-delegate
/// "<task>"`, so the exact spelling must reach `Command::RunTask.no_delegate`.
/// What: parses the closure command and its no-flag twin.
/// Test: this test.
#[test]
fn run_task_no_delegate_flag_parses() {
    assert!(
        no_delegate_of(&["tcode", "run-task", "engineer", "--no-delegate", "do it"]),
        "--no-delegate must set no_delegate"
    );
    assert!(
        !no_delegate_of(&["tcode", "run-task", "engineer", "do it"]),
        "omitting --no-delegate must leave it false"
    );
}

/// Why (#12707): `tcode tui` must accept the same model flags as `run-task`,
/// through the one shared clap struct.
/// What: parses each subcommand with all four flags and with none; the flags
/// land in `models`, and their absence leaves the default selection.
/// Test: this test.
#[test]
fn tui_and_run_task_parse_the_shared_model_flags() {
    use trusty_code::provider::{ModelSelection, RouteProvider};

    let flags = [
        "--pm-model",
        "opus",
        "--engineer-model",
        "sonnet",
        "--pm-provider",
        "bedrock",
        "--engineer-provider",
        "openrouter",
    ];
    let expected = ModelSelection {
        pm_model: Some("opus".into()),
        engineer_model: Some("sonnet".into()),
        pm_provider: Some(RouteProvider::Bedrock),
        engineer_provider: Some(RouteProvider::OpenRouter),
    };
    let models_of =
        |argv: Vec<&str>| match Cli::try_parse_from(argv).expect("argv must parse").command {
            Command::Tui { models, .. } | Command::RunTask { models, .. } => models,
            other => panic!("unexpected {:?}", std::mem::discriminant(&other)),
        };

    let mut tui = vec!["tcode", "tui"];
    tui.extend(flags);
    assert_eq!(models_of(tui), expected);
    assert_eq!(models_of(vec!["tcode", "tui"]), ModelSelection::default());

    let mut run_task = vec!["tcode", "run-task", "pm", "do it"];
    run_task.extend(flags);
    assert_eq!(models_of(run_task), expected);

    assert!(
        Cli::try_parse_from(["tcode", "tui", "--pm-provider", "nope"]).is_err(),
        "an unknown provider is rejected"
    );
}

/// Parse argv through the real `Cli` and return the `Tui` variant's resolved
/// `delegate` mode.
fn tui_delegate_of(argv: &[&str]) -> bool {
    let cli = Cli::try_parse_from(argv).expect("argv must parse");
    match cli.command {
        Command::Tui { delegate, .. } => delegate,
        other => panic!("expected Tui, got {:?}", std::mem::discriminant(&other)),
    }
}

/// Why (#12780, owner decision D3d): `tcode tui` with no mode flag runs in
/// manager (PM / delegate) mode. This test fails if that default changes.
/// What: a bare `tcode tui` and an explicit `--delegate` resolve to delegate
/// mode; `--no-delegate` resolves to the solo agent.
/// Test: this test.
#[test]
fn tui_defaults_to_manager_mode() {
    assert!(
        tui_delegate_of(&["tcode", "tui"]),
        "`tcode tui` with no mode flag must run in manager (delegate) mode"
    );
    assert!(
        tui_delegate_of(&["tcode", "tui", "--delegate"]),
        "an explicit --delegate must keep manager mode"
    );
    assert!(
        !tui_delegate_of(&["tcode", "tui", "--no-delegate"]),
        "--no-delegate must select the solo agent"
    );
    assert!(
        Cli::try_parse_from(["tcode", "tui", "--delegate", "--no-delegate"]).is_err(),
        "the two mode flags conflict"
    );
}

/// `run-task --help` states what micro mode's sandbox does not stop, and that
/// a direct command-line run has no trusty-mpm guard (#13775).
///
/// Test: this test.
#[test]
fn run_task_help_states_the_limits_of_micro_mode() {
    let mut cli = <Cli as clap::CommandFactory>::command();
    let run_task = cli
        .find_subcommand_mut("run-task")
        .expect("run-task is a subcommand");
    let help = run_task.render_long_help().to_string();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for needed in [
        "`micro`",
        "limits file writes only",
        "can read any file the user can read",
        "can use the network",
        "ask a service outside the sandbox",
        "check its config and hooks before you run git there",
        "Build output must go inside the project",
        "may not be `/`, the home directory or a directory above it",
        "also refused when the home directory cannot be determined",
        "permissions, ownership, attributes or timestamps",
        "kernel 6.2",
        "no trusty-mpm guard",
        "40 in micro mode",
    ] {
        assert!(help.contains(needed), "{needed:?} is missing: {help}");
    }
}
