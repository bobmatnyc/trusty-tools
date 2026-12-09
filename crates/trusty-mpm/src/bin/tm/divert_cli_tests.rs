//! CLI parsing for the bulk-read diversion pair (#6887).
//!
//! Why: split out of `tests_behavior_a_tests.rs`, which sits 6 SLOC under the
//! 500-SLOC production cap — the same companion-file convention
//! `install_policy_tests.rs` and `tests_behavior_2903_skills_tests.rs` follow.
//! What: asserts `tm hook --divert-check` and `tm divert bulk-read` parse. The
//! launcher registers the first as a `PreToolUse` hook and the first's block
//! reason names the second, so a parse failure in either wires the feature to a
//! command that does not exist.
//! Test: this module IS the test suite.

use clap::Parser;

use crate::cli::{Cli, Command};

/// Why (#6887): the managed launcher registers `tm hook --divert-check` as the
/// bulk-read diversion hook, and `tm divert bulk-read` is the command its block
/// reason names. Both must parse, or the feature is wired to commands that do
/// not exist.
#[test]
fn cli_parses_hook_divert_check() {
    let cli = Cli::try_parse_from(["trusty-mpm", "hook", "--divert-check"]).unwrap();
    assert!(matches!(
        cli.command.unwrap(),
        Command::Hook {
            pm_guard: false,
            divert_check: true,
            prompt_feedback: false,
            egress_guard: false,
            standing_rules: false,
            turn_task: false,
            pm_guard_shadow: false,
            completion_evidence: false,
            capture_prompt: false
        }
    ));
}

/// Why (#6887): see above — this is the worker half of the pair.
/// What: the files are required, `--prompt` is optional, and `--timeout-secs`
/// carries its default.
#[test]
fn cli_parses_divert_bulk_read() {
    let cli = Cli::try_parse_from([
        "trusty-mpm",
        "divert",
        "bulk-read",
        "a.rs",
        "b.rs",
        "--prompt",
        "what does this do?",
    ])
    .unwrap();
    match cli.command.unwrap() {
        Command::Divert {
            action:
                crate::cli::DivertAction::BulkRead {
                    files,
                    prompt,
                    timeout_secs,
                },
        } => {
            assert_eq!(files.len(), 2);
            assert_eq!(prompt.as_deref(), Some("what does this do?"));
            assert_eq!(
                timeout_secs,
                crate::commands::divert_worker::DEFAULT_TIMEOUT_SECS
            );
        }
        other => panic!("expected Divert, got {other:?}"),
    }

    // At least one file is required.
    assert!(
        Cli::try_parse_from(["trusty-mpm", "divert", "bulk-read"]).is_err(),
        "bulk-read must require at least one file"
    );
}

/// #11033: `tm savings status` parses with its three flags and defaults.
#[test]
fn cli_parses_savings_status() {
    let cli = Cli::try_parse_from([
        "trusty-mpm",
        "savings",
        "status",
        "--by",
        "subagent",
        "--days",
        "3",
        "--json",
    ])
    .unwrap();
    match cli.command.expect("command") {
        Command::Savings {
            action: crate::cli::SavingsAction::Status { by, days, json },
        } => {
            assert_eq!(by, crate::cli::SavingsGroupArg::Subagent);
            assert_eq!(days, 3);
            assert!(json);
        }
        other => panic!("expected Savings, got {other:?}"),
    }
}

/// #12897: `tm turns` parses its three flags and defaults.
#[test]
fn cli_parses_turns() {
    let cli = Cli::try_parse_from([
        "trusty-mpm",
        "turns",
        "--session",
        "s1",
        "--json",
        "--limit",
        "5",
    ])
    .unwrap();
    match cli.command.expect("command") {
        Command::Turns(args) => {
            assert_eq!(args.session.as_deref(), Some("s1"));
            assert!(args.json);
            assert_eq!(args.limit, 5);
        }
        other => panic!("expected Turns, got {other:?}"),
    }
    let cli = Cli::try_parse_from(["trusty-mpm", "turns"]).unwrap();
    match cli.command.expect("command") {
        Command::Turns(args) => {
            assert_eq!((args.session, args.json, args.limit), (None, false, 50))
        }
        other => panic!("expected Turns, got {other:?}"),
    }
    assert!(crate::commands::socket_dispatch::ignores_url(&Some(
        Command::Turns(crate::cli::TurnsArgs {
            session: None,
            json: false,
            limit: 0,
        })
    )));
}
