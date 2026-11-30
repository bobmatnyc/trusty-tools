//! Tests for `tm architect sched` (#9171).

use std::path::{Path, PathBuf};

use clap::{CommandFactory as _, Parser as _};
use trusty_mpm::core::architect_bin::INSTALL_COMMAND;

use super::*;
use crate::cli::{ArchitectAction, Cli, Command};

/// The `tm architect sched` arguments clap collected from `args`.
fn parse_sched(args: &[&str]) -> Vec<String> {
    let mut argv = vec!["tm", "architect", "sched"];
    argv.extend_from_slice(args);
    match Cli::try_parse_from(argv).map(|c| c.command) {
        Ok(Some(Command::Architect {
            action: Some(ArchitectAction::Sched { args }),
        })) => args,
        other => panic!("expected tm architect sched, got {other:?}"),
    }
}

/// A resolver that looks only in `dir`, standing in for `PATH` and `CARGO_HOME`.
fn in_dir(dir: &Path) -> impl Fn(&str) -> Option<PathBuf> + '_ {
    move |name| {
        let p = dir.join(name);
        p.is_file().then_some(p)
    }
}

/// Every word after `sched` reaches the scheduler, hyphen-led flags included.
#[test]
fn cli_parses_architect_sched_passthrough() {
    assert!(parse_sched(&[]).is_empty());
    assert_eq!(parse_sched(&["status", "--json"]), ["status", "--json"]);
    assert_eq!(
        parse_sched(&["plist", "--exe", "/x", "-v"]),
        ["plist", "--exe", "/x", "-v"]
    );
}

/// `tm architect --help` names the new verb.
#[test]
fn architect_help_lists_sched() {
    let mut cmd = Cli::command();
    let architect = cmd
        .find_subcommand_mut("architect")
        .expect("`tm architect` exists");
    let help = architect.render_help().to_string();
    assert!(
        help.lines().any(|l| l.trim_start().starts_with("sched ")),
        "{help}"
    );
}

/// A missing scheduler is `require()`'s error: it names the binary and the
/// install command, and nothing is spawned.
#[test]
fn sched_missing_binary_reports_the_require_error() {
    let empty = tempfile::tempdir().expect("tempdir");
    let err = status_with(&["status".to_owned()], &in_dir(empty.path()))
        .expect_err("no scheduler installed");
    assert!(
        err.contains("`trusty-architect-sched` is not installed"),
        "{err}"
    );
    assert!(err.contains(INSTALL_COMMAND), "{err}");
}

/// The resolved scheduler gets the arguments and its exit code is returned.
#[cfg(unix)]
#[test]
fn sched_passes_args_and_propagates_the_exit_code() {
    let dir = tempfile::tempdir().expect("tempdir");
    let seen = dir.path().join("argv.txt");
    let body = format!("#!/bin/sh\necho \"$@\" > '{}'\nexit 7\n", seen.display());
    trusty_common::exec_stub::write_executable(&dir.path().join(SCHED_BIN), body)
        .expect("install the stub");
    let args = ["status".to_owned(), "--json".to_owned()];
    assert_eq!(status_with(&args, &in_dir(dir.path())), Ok(7));
    let argv = std::fs::read_to_string(&seen).expect("the stub ran");
    assert_eq!(argv.trim_end(), "status --json");
}
