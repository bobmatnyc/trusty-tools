//! Tests for the `trusty-memory-admin` clap tree (mm-T0q, refs #14699).

use clap::{CommandFactory, Parser};

use super::{ADMIN_BIN, AdminCli, AdminCommand, moved_to_admin};

/// Why: every verb that left `trusty-memory` must parse here with the
/// arguments it took there, or an operator's recovery command breaks.
/// Catches: a verb dropped in the move, or a flag renamed on the way.
/// Test: itself.
#[test]
fn every_admin_verb_parses() {
    AdminCli::command().debug_assert();
    let cases: &[&[&str]] = &[
        &["import", "kuzu", "--discover"],
        &[
            "kg-rebuild",
            "--palace",
            "p",
            "--purge-stale-subjects",
            "--dry-run",
        ],
        &["rooms", "backfill", "--palace", "p", "--apply"],
        &["palace", "stats", "p"],
        &["palace", "compact", "p", "--dry-run"],
        &["palace", "legacy-kg", "p"],
        &["palace", "deletions", "p"],
        &["palace", "reclaim"],
        &["palace", "backup", "p"],
        &["palace", "restore", "/tmp/snap"],
        &["palace", "migrate", "--all", "--dry-run"],
        &["audit", "secrets", "--count-only"],
        &["backfill-report", "--palace", "p", "--json"],
        &["doctor"],
    ];
    for args in cases {
        let argv = std::iter::once(ADMIN_BIN).chain(args.iter().copied());
        let parsed = AdminCli::try_parse_from(argv);
        assert!(parsed.is_ok(), "{args:?}: {:?}", parsed.err());
    }
    let parsed = AdminCli::try_parse_from([ADMIN_BIN, "backfill-report"]).expect("parse");
    match parsed.command {
        AdminCommand::BackfillReport(options) => assert_eq!(options.min_injections, 1),
        other => panic!("{other:?}"),
    }
}

/// Why: `kg-rebuild --dry-run` alone previews nothing; the group rule must
/// survive the move into a shared argument struct.
/// Catches: the `kg_maintenance` group lost from the subcommand.
/// Test: itself.
#[test]
fn kg_rebuild_dry_run_still_requires_a_maintenance_pass() {
    assert!(AdminCli::try_parse_from([ADMIN_BIN, "kg-rebuild", "--dry-run"]).is_err());
}

/// Why: the pointer is the whole answer `trusty-memory` gives for a moved
/// verb; it must name the binary and the verb.
/// Catches: a pointer that names the wrong binary or drops the verb.
/// Test: itself.
#[test]
fn moved_verb_names_the_admin_binary() {
    let text = moved_to_admin("palace compact").to_string();
    assert!(
        text.contains("trusty-memory-admin palace compact"),
        "{text}"
    );
}
