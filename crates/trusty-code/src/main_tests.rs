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
