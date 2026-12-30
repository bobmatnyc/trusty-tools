//! Tests for the daemon-only `trusty-memory palace` verbs (mm-T0q).

use clap::Parser;

use super::{PalaceAction, dispatch, dispatch_at};
use crate::client::DaemonDown;

/// Parses one `palace` subcommand the way the binary does.
#[derive(Debug, Parser)]
struct Wrap {
    #[command(subcommand)]
    action: PalaceAction,
}

fn action(args: &[&str]) -> PalaceAction {
    let argv = std::iter::once("palace").chain(args.iter().copied());
    Wrap::try_parse_from(argv).expect("parse").action
}

/// Every path under `dir`, for a before/after comparison.
fn tree(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out: Vec<_> = walk(dir);
    out.sort();
    out
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            out.extend(walk(&path));
        }
        out.push(path);
    }
    out
}

/// Why: owner direction 2026-12-30 — with the daemon down, the daemon verbs
/// must fail with the clear `DaemonDown` error, never fall back to a store.
/// Catches: a probe failure downgraded to "go offline", or a dial error that
/// loses the not-running explanation.
/// Test: itself.
#[tokio::test]
async fn daemon_only_verbs_with_the_daemon_down_error_and_leave_the_store_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let palace = dir.path().join("palaces").join("p");
    std::fs::create_dir_all(&palace).expect("mkdir");
    std::fs::write(palace.join("palace.json"), "{}").expect("write");
    let before = tree(dir.path());
    let dead = dir.path().join("absent.sock");
    for args in [
        &["backup", "p"][..],
        &["migrate", "p"],
        &["migrate", "--all"],
    ] {
        let err = dispatch_at(&dead, action(args))
            .await
            .expect_err("daemon down must error");
        assert!(
            err.downcast_ref::<DaemonDown>().is_some(),
            "{args:?}: {err:#}"
        );
        assert!(
            format!("{err:#}").contains("trusty-memory start"),
            "{err:#}"
        );
    }
    assert_eq!(tree(dir.path()), before, "nothing under the root changed");
}

/// Why: a verb that moved to `trusty-memory-admin` must name it and must not
/// reach a handler, a socket or the data root.
/// Catches: a moved verb routed to its store-opening handler.
/// Test: itself.
#[tokio::test]
async fn moved_palace_verbs_answer_the_admin_pointer() {
    for (args, verb) in [
        (&["stats", "p"][..], "palace stats"),
        (&["compact", "p"], "palace compact"),
        (&["legacy-kg", "p"], "palace legacy-kg"),
        (&["deletions", "p"], "palace deletions"),
        (&["reclaim"], "palace reclaim"),
        (&["restore", "/nonexistent/snap"], "palace restore"),
    ] {
        let err = dispatch(action(args)).await.expect_err("moved");
        let text = err.to_string();
        assert!(
            text.contains(&format!("trusty-memory-admin {verb}")),
            "{text}"
        );
    }
}
