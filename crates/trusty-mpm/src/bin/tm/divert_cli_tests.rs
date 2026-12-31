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

/// #13629: `tm savings record` takes the two summarizer row kinds and no
/// third, and help names the cross-session `read_id` rule.
#[test]
fn cli_parses_savings_record_read_and_build() {
    let read = Cli::try_parse_from([
        "trusty-mpm",
        "savings",
        "record",
        "read",
        "--session-id",
        "s1",
        "--read-id",
        "r1",
        "--doc-version",
        "sha256-a",
        "--form",
        "summary",
        "--full-tokens",
        "1000",
        "--returned-tokens",
        "200",
        "--input-per-million",
        "3",
        "--estimated",
    ])
    .expect("read parses");
    match read.command.expect("command") {
        Command::Savings {
            action:
                crate::cli::SavingsAction::Record {
                    kind:
                        crate::cli::SavingsRecordKind::Read {
                            read_id,
                            full_tokens,
                            model_source,
                            estimated,
                            ..
                        },
                },
        } => {
            assert_eq!(read_id, "r1");
            assert_eq!(full_tokens, 1000);
            assert_eq!(model_source, "");
            assert!(estimated);
        }
        other => panic!("expected savings record read, got {other:?}"),
    }
    let build = Cli::try_parse_from([
        "trusty-mpm",
        "savings",
        "record",
        "build",
        "--session-id",
        "s1",
        "--doc-version",
        "sha256-a",
        "--input-tokens",
        "300",
        "--output-tokens",
        "100",
        "--cost-usd",
        "0.0012",
    ])
    .expect("build parses");
    assert!(matches!(
        build.command,
        Some(Command::Savings {
            action: crate::cli::SavingsAction::Record {
                kind: crate::cli::SavingsRecordKind::Build { .. }
            }
        })
    ));
    assert!(
        Cli::try_parse_from(["trusty-mpm", "savings", "record", "divert"]).is_err(),
        "only read and build are row kinds"
    );
    let help = Cli::try_parse_from(["trusty-mpm", "savings", "record", "read", "--help"])
        .expect_err("help exits")
        .to_string();
    assert!(help.contains("unique across sessions"), "{help}");
}

/// #13629: the read price is optional, its label needs it, and help names the
/// default.
#[test]
fn cli_savings_record_read_price_is_optional() {
    let parse = |extra: &[&str]| {
        let mut argv = vec!["trusty-mpm", "savings", "record", "read"];
        argv.extend(["--session-id", "s1", "--read-id", "r1"]);
        argv.extend(["--doc-version", "sha256-a", "--form", "summary"]);
        argv.extend(["--full-tokens", "1000", "--returned-tokens", "200"]);
        argv.extend(extra);
        Cli::try_parse_from(argv)
    };
    let cli = parse(&[]).expect("a read without a price parses");
    assert!(matches!(
        cli.command,
        Some(Command::Savings {
            action: crate::cli::SavingsAction::Record {
                kind: crate::cli::SavingsRecordKind::Read {
                    input_per_million: None,
                    ..
                }
            }
        })
    ));
    let err = parse(&["--model-source", "statusline"])
        .expect_err("a label without the price it labels is refused");
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    assert!(err.to_string().contains("--input-per-million"), "{err}");
    parse(&["--model-source", "x", "--input-per-million", "3"]).expect("both parse");
    let help = parse(&["--help"]).expect_err("help exits").to_string();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(help.contains("no known price"), "{help}");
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
