//! Per-index freshness and duplicate class (#10534).
//!
//! Why: #10534 items 1 and 2 — every index row carries `freshness` and
//! `duplicate_class`, the classifier reproduces the design brief's live table,
//! and a failed git probe reads `unknown`, never `fresh`.
//! What: one fixture over a main checkout, its worktree, a missing root, a
//! nested root and a same-content pair, read through `GET /indexes?details=true`
//! and the one-index report `index_status` reads; then one unit test per
//! freshness value and the failure paths. These tests run a real `git` (as `reconcile_tests.rs` does); none is
//! `#[ignore]`d.
//! Test: this module. Run with `cargo test -p trusty-search index_hygiene_10534`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use tokio::sync::RwLock;

use super::index_hygiene::{
    classify_rows, duplicate_classes, freshness, freshness_with, report_with, Bounds,
    DuplicateClass, Freshness, Member, Presence,
};
use super::indexes::{list_indexes_report, ListIndexesParams};
use super::state::SearchAppState;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::service::persistence::{save_index_registry_at, PersistedIndex};
use crate::service::project_resolve::{Candidate, RootKind};

/// A git program that cannot start, to force every git probe to fail.
const NO_GIT: &str = "/nonexistent/trusty-search-10534/git";

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_secs()
}

/// Run `git args` in `dir` with a throwaway identity; panic on failure.
/// Returns stdout, trimmed.
fn git(dir: &Path, args: &[&str], env: &[(&str, String)]) -> String {
    let mut cmd = Command::new("git");
    cmd.args([
        "-c",
        "user.email=t@example.com",
        "-c",
        "user.name=t",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
    ])
    .args(args)
    .current_dir(dir);
    for (key, value) in env {
        cmd.env(key, value);
    }
    let out = cmd.output().expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repo at `dir` with one commit holding `files`.
fn committed_repo(dir: &Path, files: &[&str]) {
    for file in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, "fn main() {}\n").expect("write");
    }
    git(dir, &["init", "-q", "-b", "main"], &[]);
    git(dir, &["add", "."], &[]);
    git(dir, &["commit", "-q", "-m", "initial"], &[]);
}

/// A non-git directory holding one source file.
fn plain_dir(dir: &Path) {
    std::fs::create_dir_all(dir).expect("mkdir");
    std::fs::write(dir.join("lib.rs"), "pub fn f() {}\n").expect("write");
}

fn row(id: &str, root: &Path, last: Option<u64>, identity: Option<&str>) -> PersistedIndex {
    PersistedIndex {
        id: id.to_string(),
        root_path: root.to_path_buf(),
        last_indexed_unix: last,
        repo_identity: identity.map(str::to_string),
        ..Default::default()
    }
}

/// A state with `rows` in a sandboxed `indexes.toml`; the `parked` ids sit in
/// the cold store, every other row is resident (with no watcher).
fn state_over(rows: &[PersistedIndex], parked: &[&str], data: &Path) -> Arc<SearchAppState> {
    let toml = data.join("indexes.toml");
    save_index_registry_at(&toml, rows).expect("seed indexes.toml");
    let registry = IndexRegistry::new();
    for r in rows.iter().filter(|r| !parked.contains(&r.id.as_str())) {
        let indexer = CodeIndexer::new(r.id.as_str(), r.root_path.clone());
        registry.register(IndexHandle::bare(
            IndexId::new(r.id.clone()),
            Arc::new(RwLock::new(indexer)),
            r.root_path.clone(),
        ));
    }
    let state = Arc::new(SearchAppState::new(registry).with_registry_path(toml));
    let cold: Vec<PersistedIndex> = rows
        .iter()
        .filter(|r| parked.contains(&r.id.as_str()))
        .cloned()
        .collect();
    state.cold_store.register_cold_entries(cold);
    state
}

/// `id -> (freshness, duplicate_class)` from `GET /indexes?details=true`,
/// resident (`indexes`) and parked (`parked`) rows alike.
async fn listed(state: &Arc<SearchAppState>) -> HashMap<String, (String, Option<String>)> {
    let params = ListIndexesParams {
        details: true,
        ..Default::default()
    };
    let body = list_indexes_report(state, &params).await;
    let mut rows = body["indexes"].as_array().expect("indexes array").clone();
    if let Some(parked) = body["parked"].as_array() {
        rows.extend(parked.iter().cloned());
    }
    rows.iter()
        .map(|e| {
            let id = e["id"].as_str().expect("id").to_string();
            let fresh = e
                .get("freshness")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_else(|| panic!("row {id} has no freshness key: {e}"))
                .to_string();
            assert!(
                e.get("duplicate_class").is_some(),
                "row {id} has no duplicate_class key: {e}"
            );
            let class = e["duplicate_class"].as_str().map(str::to_string);
            (id, (fresh, class))
        })
        .collect()
}

/// The regression: the live table's classes, the winner, and each freshness
/// arm the fixture can reach, through the HTTP body (#10534).
///
/// Why: on `origin/main` the rows carry neither key, so this fails there.
/// What: `main` (a main checkout) is the winner; its worktree, a missing root,
/// a root nested in `main` and the older of a `content:` pair are classified.
/// Resident rows have no watcher here, so an unchanged one reads `unwatched`;
/// the parked `twin-a` reads `fresh`.
/// Then a commit past `main`'s stamp reads `behind` (also in the one-index
/// report `index_status` uses), and a git that cannot start reads `unknown`
/// for every git root.
/// Test: this function.
#[tokio::test]
#[serial_test::parallel]
async fn freshness_and_duplicate_class_reproduce_the_live_table_10534() {
    let base_dir = tempfile::tempdir().expect("tempdir");
    let base = std::fs::canonicalize(base_dir.path()).expect("canonical base");
    let data = tempfile::tempdir().expect("data dir");
    let repo = base.join("repo");
    committed_repo(&repo, &["README.md", "docs/guide.md"]);
    let wt = base.join("wt");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat",
            wt.to_str().expect("utf8"),
        ],
        &[],
    );
    let (twin_a, twin_b) = (base.join("plain-a"), base.join("plain-b"));
    plain_dir(&twin_a);
    plain_dir(&twin_b);
    let now = now_unix();
    let rows = vec![
        row("main", &repo, Some(now), None),
        row("wt", &wt, Some(now), None),
        row("gone", &base.join("gone"), Some(now), None),
        row("nested", &repo.join("docs"), None, None),
        row("twin-a", &twin_a, Some(now + 3600), Some("content:10534")),
        row("twin-b", &twin_b, Some(now - 3600), Some("content:10534")),
    ];
    let state = state_over(&rows, &["twin-a"], data.path());

    let got = listed(&state).await;
    let expect = |id: &str, fresh: &str, class: Option<&str>| {
        let (f, c) = got
            .get(id)
            .unwrap_or_else(|| panic!("no row {id}: {got:?}"));
        assert_eq!(f, fresh, "{id} freshness: {got:?}");
        assert_eq!(c.as_deref(), class, "{id} duplicate_class: {got:?}");
    };
    expect("main", "unwatched", None);
    expect("wt", "unwatched", Some("worktree"));
    expect("gone", "root_missing", Some("orphan"));
    expect("nested", "never_indexed", Some("nested_root"));
    expect("twin-a", "fresh", None);
    expect("twin-b", "behind", Some("content_twin"));

    std::fs::write(repo.join("CHANGE.md"), "x\n").expect("write");
    git(&repo, &["add", "CHANGE.md"], &[]);
    let date = format!("{} +0000", now + 120);
    git(
        &repo,
        &["commit", "-q", "-m", "past the stamp"],
        &[("GIT_COMMITTER_DATE", date)],
    );
    let got = listed(&state).await;
    assert_eq!(
        got["main"].0, "behind",
        "a commit past last_indexed: {got:?}"
    );
    assert!(got["main"].1.is_none(), "main stays the winner: {got:?}");

    // `index_status` reads this one-index report; its body is not built here
    // because the identity it carries mints a file in the host data dir.
    let one = report_with(&state, Some("main"), "git").await;
    assert_eq!(one.len(), 1, "only the named index is probed: {one:?}");
    assert_eq!(one["main"].freshness, Freshness::Behind);
    assert!(one["main"].duplicate_class.is_none());

    let forced = report_with(&state, None, NO_GIT).await;
    for id in ["main", "wt"] {
        assert_eq!(forced[id].freshness, Freshness::Unknown, "{id}: {forced:?}");
    }
    assert_eq!(forced["gone"].freshness, Freshness::RootMissing);
}

/// A member over `root` that ruling f7 classifies as `kind`.
fn member(id: &str, root: &Path, kind: RootKind, last: Option<u64>) -> Member {
    Member {
        candidate: Candidate {
            index_id: id.to_string(),
            root_path: root.to_path_buf(),
            repo_identity: None,
            kind,
            resident: true,
            reindexed_unix: last,
            corpus_modified_unix: None,
            colocated: false,
            additional_roots: Vec::new(),
        },
        presence: Presence::Present,
        last_indexed_unix: last,
        indexed_head_sha: None,
        unwatched: false,
    }
}

/// Why: ruling f7 picks the winner of two indexes over one root; the newer
/// corpus wins between equal kinds and the other is `same_root`.
/// Test: this function.
#[test]
#[serial_test::parallel]
fn same_root_pair_keeps_the_f7_winner_10534() {
    let root = PathBuf::from("/srv/one-root-10534");
    let members = vec![
        member("older", &root, RootKind::MainCheckout, Some(100)),
        member("newer", &root, RootKind::MainCheckout, Some(200)),
    ];
    let classes = duplicate_classes(&members);
    assert_eq!(classes.get("older"), Some(&DuplicateClass::SameRoot));
    assert!(!classes.contains_key("newer"), "the f7 winner has no class");
}

/// Why: `fresh` needs a probe that saw nothing newer than the stamp.
/// Test: this function.
#[test]
#[serial_test::parallel]
fn freshness_is_fresh_when_nothing_changed_since_the_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    plain_dir(dir.path());
    let m = member("f", dir.path(), RootKind::Checkout, Some(now_unix() + 3600));
    assert_eq!(freshness(&m, "git"), Freshness::Fresh);
}

/// Why: a file written after the stamp makes a non-git index `behind`.
/// Test: this function.
#[test]
#[serial_test::parallel]
fn freshness_is_behind_when_a_file_is_newer_than_the_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    plain_dir(dir.path());
    let m = member("b", dir.path(), RootKind::Checkout, Some(1));
    assert_eq!(freshness(&m, "git"), Freshness::Behind);
}

/// Why: a resident index indexed at another HEAD is `behind` even when the
/// stamp postdates every commit.
/// Test: this function.
#[test]
#[serial_test::parallel]
fn freshness_is_behind_when_head_moved_past_the_indexed_sha() {
    let dir = tempfile::tempdir().expect("tempdir");
    committed_repo(dir.path(), &["lib.rs"]);
    let mut m = member(
        "h",
        dir.path(),
        RootKind::MainCheckout,
        Some(now_unix() + 3600),
    );
    assert_eq!(
        freshness(&m, "git"),
        Freshness::Fresh,
        "same HEAD, clean tree"
    );
    m.indexed_head_sha = Some("0".repeat(40));
    assert_eq!(freshness(&m, "git"), Freshness::Behind);
}

/// Why: an unbuilt index has no stamp; a 0 stamp is unset, not the epoch.
/// Test: this function.
#[test]
#[serial_test::parallel]
fn freshness_is_never_indexed_without_a_stamp() {
    let dir = tempfile::tempdir().expect("tempdir");
    for last in [None, Some(0)] {
        let m = member("n", dir.path(), RootKind::Checkout, last);
        assert_eq!(freshness(&m, "git"), Freshness::NeverIndexed, "{last:?}");
    }
}

/// Why: a missing root is `root_missing`, whatever its stamp.
/// Test: this function.
#[test]
#[serial_test::parallel]
fn freshness_is_root_missing_for_a_missing_root() {
    let mut m = member("m", Path::new("/gone-10534"), RootKind::Orphaned, Some(1));
    m.presence = Presence::Missing;
    assert_eq!(freshness(&m, "git"), Freshness::RootMissing);
}

/// Why: a root the daemon declines to judge (`/Volumes`, a missing parent)
/// is `unknown`, never `fresh`.
/// Test: this function.
#[test]
#[serial_test::parallel]
fn freshness_is_unknown_for_an_unjudged_root() {
    let mut m = member(
        "u",
        Path::new("/Volumes/x-10534"),
        RootKind::Indeterminate,
        Some(1),
    );
    m.presence = Presence::Unknown;
    assert_eq!(freshness(&m, "git"), Freshness::Unknown);
}

/// Why: an unreadable root cannot be walked, so it is `unknown`, not `fresh`.
/// Test: this function.
#[cfg(unix)]
#[test]
#[serial_test::parallel]
fn freshness_is_unknown_for_an_unreadable_root() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("locked");
    plain_dir(&root);
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let m = member("r", &root, RootKind::Checkout, Some(now_unix() + 3600));
    let got = freshness(&m, "git");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("restore");
    assert_eq!(got, Freshness::Unknown);
}

/// Why: a git that errors (an unborn HEAD) or cannot start reads `unknown`.
/// Test: this function.
#[test]
#[serial_test::parallel]
fn freshness_is_unknown_when_git_errors() {
    let unborn = tempfile::tempdir().expect("tempdir");
    git(unborn.path(), &["init", "-q", "-b", "main"], &[]);
    let m = member(
        "e",
        unborn.path(),
        RootKind::MainCheckout,
        Some(now_unix() + 3600),
    );
    assert_eq!(freshness(&m, "git"), Freshness::Unknown, "git log fails");

    let repo = tempfile::tempdir().expect("tempdir");
    committed_repo(repo.path(), &["lib.rs"]);
    let m = member(
        "s",
        repo.path(),
        RootKind::MainCheckout,
        Some(now_unix() + 3600),
    );
    assert_eq!(
        freshness(&m, NO_GIT),
        Freshness::Unknown,
        "git cannot start"
    );
}

/// Why: design brief section 4 — `unwatched` is "Resident, root present, no
/// active watcher"; `fresh` needs a live watcher or a parked index. A change
/// still reads `behind`.
/// Test: this function.
#[test]
#[serial_test::parallel]
fn freshness_is_unwatched_for_a_resident_index_with_no_watcher() {
    let dir = tempfile::tempdir().expect("tempdir");
    plain_dir(dir.path());
    let mut m = member("w", dir.path(), RootKind::Checkout, Some(now_unix() + 3600));
    m.unwatched = true;
    assert_eq!(freshness(&m, "git"), Freshness::Unwatched);
    m.unwatched = false;
    assert_eq!(freshness(&m, "git"), Freshness::Fresh, "watched or parked");
    m.unwatched = true;
    m.last_indexed_unix = Some(1);
    assert_eq!(freshness(&m, "git"), Freshness::Behind, "a change wins");
}

/// Why: a parked index has no in-memory SHA; its persisted
/// `indexed_head_sha` must still catch a HEAD that moved back (HIGH-1).
/// What: indexed at the second commit, then `reset --hard` to the first, so
/// neither the commit time nor the clean tree says anything changed.
/// Test: this function.
#[test]
#[serial_test::parallel]
fn a_parked_repo_reset_to_an_older_commit_reads_behind() {
    let dir = tempfile::tempdir().expect("tempdir");
    committed_repo(dir.path(), &["lib.rs"]);
    let first = git(dir.path(), &["rev-parse", "HEAD"], &[]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn g() {}\n").expect("write");
    git(dir.path(), &["commit", "-q", "-am", "second"], &[]);
    let second = git(dir.path(), &["rev-parse", "HEAD"], &[]);
    git(dir.path(), &["reset", "-q", "--hard", first.as_str()], &[]);
    let mut parked = row("parked", dir.path(), Some(now_unix() + 3600), None);
    parked.indexed_head_sha = Some(second);
    let got = classify_rows(&[parked], &[], &["parked".to_string()], "git");
    assert_eq!(got["parked"].freshness, Freshness::Behind, "{got:?}");
}

/// Why: a hung or huge root must not hold the probe; a bound hit is
/// `unknown`, never `fresh` (HIGH-2).
/// Test: this function.
#[test]
#[serial_test::parallel]
fn freshness_is_unknown_when_a_probe_bound_is_hit() {
    let dir = tempfile::tempdir().expect("tempdir");
    plain_dir(dir.path());
    for name in ["a.rs", "b.rs", "c.rs", "d.rs"] {
        std::fs::write(dir.path().join(name), "pub fn f() {}\n").expect("write");
    }
    let m = member(
        "bound",
        dir.path(),
        RootKind::Checkout,
        Some(now_unix() + 3600),
    );
    assert_eq!(
        freshness(&m, "git"),
        Freshness::Fresh,
        "control: within bounds"
    );
    let later = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let few = Bounds {
        deadline: later,
        max_entries: 2,
    };
    assert_eq!(
        freshness_with(&m, "git", few),
        Freshness::Unknown,
        "entry bound"
    );
    let expired = Bounds {
        deadline: std::time::Instant::now(),
        max_entries: 1_000,
    };
    assert_eq!(
        freshness_with(&m, "git", expired),
        Freshness::Unknown,
        "deadline"
    );
}

/// Why: the reconcile walk skips an unreadable subtree and would answer
/// `fresh`; the probe's own walk must read `unknown` (fail-open MEDIUM).
/// Test: this function.
#[cfg(unix)]
#[test]
#[serial_test::parallel]
fn freshness_is_unknown_for_an_unreadable_subdirectory() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    plain_dir(dir.path());
    let locked = dir.path().join("locked");
    plain_dir(&locked);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let m = member(
        "sub",
        dir.path(),
        RootKind::Checkout,
        Some(now_unix() + 3600),
    );
    let got = freshness(&m, "git");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("restore");
    assert_eq!(got, Freshness::Unknown);
}

/// Why: HEAD can be read while `git status` fails; the probe must not read
/// that as a clean tree.
/// What: a stub git refuses `status` and passes every other call to `git`.
/// Test: this function.
#[cfg(unix)]
#[test]
#[serial_test::parallel]
fn freshness_is_unknown_when_only_git_status_fails() {
    let repo = tempfile::tempdir().expect("tempdir");
    committed_repo(repo.path(), &["lib.rs"]);
    let bin = tempfile::tempdir().expect("stub dir");
    let stub = bin.path().join("git-status-fails");
    let body =
        "#!/bin/sh\nfor a in \"$@\"; do\n  [ \"$a\" = status ] && exit 1\ndone\nexec git \"$@\"\n";
    trusty_common::exec_stub::write_executable(&stub, body).expect("write stub");
    let m = member(
        "st",
        repo.path(),
        RootKind::MainCheckout,
        Some(now_unix() + 3600),
    );
    assert_eq!(freshness(&m, "git"), Freshness::Fresh, "control: real git");
    let stub = stub.to_str().expect("utf8 stub path");
    assert_eq!(freshness(&m, stub), Freshness::Unknown);
}
