//! `run --skills-repo` / `--skills-base-sha` parsing and options (#13456).
//!
//! Why: criteria 1, 2 and 3 — the flags are listed in `--help`, each needs
//! the other and both refuse a positional PR or `--base`, and without them
//! both values reach the library builder as `None`.

use clap::{CommandFactory as _, Parser as _, error::ErrorKind};

use super::*;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567"; // pragma: allowlist secret

fn parse(argv: &[&str]) -> Result<RunArgs, clap::Error> {
    RunArgs::try_parse_from(std::iter::once("run").chain(argv.iter().copied()))
}

/// Criterion 1: `run --help` lists both flags with their value names.
#[test]
fn run_help_lists_the_skills_flags() {
    let help = RunArgs::command().render_long_help().to_string();
    assert!(help.contains("--skills-repo <OWNER/REPO>"), "{help}");
    assert!(help.contains("--skills-base-sha <SHA>"), "{help}");
}

/// Criterion 2: one flag alone is a usage error.
#[test]
fn one_skills_flag_alone_is_a_usage_error() {
    for argv in [
        &["--local-diff", "-", "--skills-repo", "acme/billing"][..],
        &["--local-diff", "-", "--skills-base-sha", SHA][..],
    ] {
        let err = parse(argv).expect_err("usage error");
        assert_eq!(err.kind(), ErrorKind::MissingRequiredArgument, "{argv:?}");
    }
}

/// Criterion 2: the flags refuse the positional `OWNER REPO PR` form and `--base`.
#[test]
fn skills_flags_conflict_with_a_pr_and_base() {
    let pin = ["--skills-repo", "acme/billing", "--skills-base-sha", SHA];
    let with = |extra: &[&'static str]| -> Vec<&'static str> {
        extra.iter().copied().chain(pin).collect()
    };
    for argv in [with(&["acme", "billing", "7"]), with(&["--base", "main"])] {
        let err = parse(&argv).expect_err("usage error");
        assert_eq!(err.kind(), ErrorKind::ArgumentConflict, "{argv:?}");
    }
    let args = parse(&with(&["--local-diff", "-"])).expect("both flags with a diff parse");
    assert_eq!(args.skills_repo.as_deref(), Some("acme/billing"));
    assert_eq!(args.skills_base_sha.as_deref(), Some(SHA));
}

/// Criterion 3: without the flags both values reach `run_review_options` as
/// `None` (its no-flags branch, `run_options_without_skills_flags_are_todays_options`);
/// a malformed value still parses, so it becomes a named skip, not a usage error.
#[test]
fn skills_flags_absent_parse_to_none_and_malformed_values_parse() {
    for argv in [&["--local-diff", "-"][..], &["acme", "billing", "7"][..]] {
        let args = parse(argv).expect("parse");
        assert_eq!((args.skills_repo, args.skills_base_sha), (None, None));
    }
    let argv = [
        "--local-diff",
        "-",
        "--skills-repo",
        "acme",
        "--skills-base-sha",
        "main",
    ];
    let args = parse(&argv).expect("clap leaves the value to the pin");
    assert_eq!(args.skills_repo.as_deref(), Some("acme"));
}
