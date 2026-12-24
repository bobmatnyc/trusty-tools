//! Unit tests for the #6926 incremental directory-size index.
//!
//! Why: "it caches" and "it refreshes incrementally" are both invisible in the
//! byte total — the same number comes back whether the index walked once or a
//! thousand times. Every claim here is therefore asserted against
//! [`super::IndexStats`]'s walk counters, so removing the caching fails a test
//! rather than merely making the dashboard slow.
//! What: the deterministic total, the zero-syscall cache hit, incremental
//! re-read of only the changed subtree, the node backstop, deletion sweeping,
//! the two refusals, symlink exclusion, the depth cap, and a refused subtree.
//! Test: this file IS the test module; run with `cargo test -p trusty-mpm`.

use super::*;
use std::fs;

/// A policy with no forbidden roots, so tests never touch `$HOME` or `/`.
///
/// Temp directories can legitimately sit under `$HOME` on some machines, so the
/// default allowlist is replaced outright rather than worked around.
fn test_policy(max_age: Duration, node_max_age: Duration) -> IndexPolicy {
    IndexPolicy {
        max_age,
        node_max_age,
        max_depth: DEFAULT_MAX_DEPTH,
        walk_budget: DEFAULT_WALK_BUDGET,
        forbidden_roots: Vec::new(),
        // Sealing off: these tests pin per-directory incremental behaviour.
        // The sealing tests below opt in through `sealing`.
        seal_max_dirs: 0,
        max_entries: None,
    }
}

/// [`always_refresh`] with sealing off and the entry cap at `max_entries`.
fn capped(max_entries: usize) -> IndexPolicy {
    IndexPolicy {
        max_entries: Some(max_entries),
        ..always_refresh()
    }
}

/// A tree of `n` sibling directories, each holding one 3-byte file, under
/// `root/wide`, plus `root/f` of 1 byte: `n + 2` directories, `3n + 1` bytes.
fn wide_tree(root: &Path, n: usize) -> u64 {
    write_file(&root.join("f"), 1);
    for i in 0..n {
        write_file(&root.join(format!("wide/{i}/f")), 3);
    }
    3 * n as u64 + 1
}

/// [`always_refresh`] with sealing at `seal_max_dirs`.
fn sealing(seal_max_dirs: usize, node_max_age: Duration) -> IndexPolicy {
    IndexPolicy {
        seal_max_dirs,
        ..test_policy(Duration::ZERO, node_max_age)
    }
}

/// How many cached nodes are sealed.
fn sealed_count(index: &DirSizeIndex) -> usize {
    index.nodes.values().filter(|n| n.sealed_dirs > 0).count()
}

/// `max_age` of zero forces a refresh on every `measure`, which is how the
/// incremental tests observe a walk at all.
fn always_refresh() -> IndexPolicy {
    test_policy(Duration::ZERO, DEFAULT_NODE_MAX_AGE)
}

/// Write a file of exactly `bytes` bytes, creating parents as needed.
fn write_file(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().expect("path has a parent")).expect("create parents");
    fs::write(path, vec![b'x'; bytes]).expect("write file");
}

/// `root/f1`=10, `root/a/f2`=20, `root/a/deep/f3`=30, `root/b/f4`=40 — 100 total
/// across four directories.
fn known_tree(root: &Path) {
    write_file(&root.join("f1"), 10);
    write_file(&root.join("a/f2"), 20);
    write_file(&root.join("a/deep/f3"), 30);
    write_file(&root.join("b/f4"), 40);
}

/// The byte total itself must be exact, not approximate — the sunburst's arc
/// angles are proportional to it.
#[test]
fn bytes_sum_the_files_in_a_known_tree() {
    let tmp = tempfile::tempdir().expect("tempdir");
    known_tree(tmp.path());

    let mut index = DirSizeIndex::with_policy(always_refresh());
    let size = index.measure(tmp.path()).expect("measure");

    assert_eq!(size.bytes, 100, "10 + 20 + 30 + 40");
    assert!(!size.truncated);
    assert!(size.unreadable.is_empty());
    assert!(!size.from_cache);
    assert_eq!(index.stats().directories_read, 4, "root, a, a/deep, b");
}

/// The regression test for the whole issue: a second read inside the cadence
/// must cost NOTHING. Delete the root cache and this fails — `directories_read`
/// climbs to 8 and `cache_hits` stays at 0.
#[test]
fn a_second_read_inside_the_cadence_performs_no_walk() {
    let tmp = tempfile::tempdir().expect("tempdir");
    known_tree(tmp.path());

    let mut index = DirSizeIndex::with_policy(test_policy(DEFAULT_MAX_AGE, DEFAULT_NODE_MAX_AGE));
    let first = index.measure(tmp.path()).expect("first measure");
    let after_first = index.stats();

    let second = index.measure(tmp.path()).expect("second measure");
    let after_second = index.stats();

    assert_eq!(
        after_second.directories_read, after_first.directories_read,
        "a cached read must not open a single directory"
    );
    assert_eq!(
        after_second.directories_revalidated, after_first.directories_revalidated,
        "a cached read must not even stat a directory"
    );
    assert_eq!(after_second.refreshes, after_first.refreshes);
    assert_eq!(after_second.cache_hits, 1);
    assert_eq!(second.bytes, first.bytes);
    assert!(second.from_cache);
    assert_eq!(
        second.measured_at, first.measured_at,
        "a cached figure reports when it was MEASURED, not when it was read"
    );
}

/// The incremental claim: after one subtree changes, only that subtree's
/// directory is listed again. Every other directory costs one stat.
#[test]
fn a_changed_subtree_is_the_only_one_re_read() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_file(&root.join("a/f"), 10);
    write_file(&root.join("b/f"), 20);
    write_file(&root.join("b/c/f"), 30);

    let mut index = DirSizeIndex::with_policy(always_refresh());
    assert_eq!(index.measure(root).expect("first measure").bytes, 60);
    let before = index.stats();
    assert_eq!(before.directories_read, 4, "root, a, b, b/c");

    // Some filesystems keep mtime at one-second resolution, so a mutation in
    // the same second as the directory's creation would be invisible. Waiting
    // past that boundary is what makes the mtime signal observable everywhere,
    // not an arbitrary settling delay.
    std::thread::sleep(Duration::from_millis(1100));
    write_file(&root.join("a/new"), 5);

    let after_change = index.measure(root).expect("second measure");
    let after = index.stats();

    assert_eq!(after_change.bytes, 65);
    assert_eq!(
        after.directories_read - before.directories_read,
        1,
        "only `a` changed, so only `a` is listed again"
    );
    assert_eq!(
        after.directories_revalidated - before.directories_revalidated,
        3,
        "root, b and b/c are reused on an unchanged mtime"
    );
}

/// A file that grows in place moves no directory mtime, so the node backstop is
/// the only thing that ever catches it.
#[test]
fn the_node_backstop_re_reads_a_file_that_grew_in_place() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_file(&root.join("log.txt"), 10);

    let mut index = DirSizeIndex::with_policy(test_policy(Duration::ZERO, Duration::ZERO));
    assert_eq!(index.measure(root).expect("first measure").bytes, 10);
    let before = index.stats();

    write_file(&root.join("log.txt"), 30);

    assert_eq!(index.measure(root).expect("second measure").bytes, 30);
    assert_eq!(
        index.stats().directories_read - before.directories_read,
        1,
        "an expired node is listed again whatever its mtime says"
    );
}

/// A removed subtree must leave the total AND the node map — a cached node for
/// a deleted worktree would otherwise outlive it.
#[test]
fn a_deleted_subtree_drops_out_of_the_total() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_file(&root.join("a/f"), 10);
    write_file(&root.join("b/f"), 20);

    let mut index = DirSizeIndex::with_policy(test_policy(Duration::ZERO, Duration::ZERO));
    assert_eq!(index.measure(root).expect("first measure").bytes, 30);
    assert!(index.nodes.contains_key(root.join("b").as_path()));

    fs::remove_dir_all(root.join("b")).expect("remove b");

    assert_eq!(index.measure(root).expect("second measure").bytes, 10);
    assert!(
        !index.nodes.contains_key(root.join("b").as_path()),
        "the sweep must drop nodes the refresh no longer reaches"
    );
}

/// The Disk dashboard deletes worktrees; a cached total must not outlive one.
#[test]
fn invalidate_forces_the_next_read_to_walk() {
    let tmp = tempfile::tempdir().expect("tempdir");
    known_tree(tmp.path());

    let mut index = DirSizeIndex::with_policy(test_policy(DEFAULT_MAX_AGE, DEFAULT_NODE_MAX_AGE));
    index.measure(tmp.path()).expect("first measure");
    index.measure(tmp.path()).expect("cached measure");
    let before = index.stats();
    assert_eq!(before.cache_hits, 1);

    index.invalidate(tmp.path());
    let after_invalidate = index.measure(tmp.path()).expect("measure after invalidate");

    assert!(!after_invalidate.from_cache);
    assert_eq!(index.stats().cache_hits, before.cache_hits);
    assert_eq!(
        index.stats().directories_read - before.directories_read,
        4,
        "invalidate drops the nodes too, so the next read is a cold walk"
    );
}

/// A link out of a worktree must neither inflate the figure nor be descended
/// into — the loop that would follow is why this is a hard rule, not a default.
#[cfg(unix)]
#[test]
fn a_symlink_is_neither_followed_nor_counted() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_file(&root.join("real/f"), 100);
    std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("symlink dir");
    std::os::unix::fs::symlink(root.join("real/f"), root.join("link_f")).expect("symlink file");

    let mut index = DirSizeIndex::with_policy(always_refresh());
    let size = index.measure(root).expect("measure");

    assert_eq!(
        size.bytes, 100,
        "the target is counted once, the links never"
    );
    assert_eq!(index.stats().directories_read, 2, "root and real only");
}

/// A subtree the OS refuses is disclosed and skipped. It must not abort the
/// measurement, because one unreadable directory anywhere in a project would
/// otherwise blank the whole Disk view.
#[cfg(unix)]
#[test]
fn an_unreadable_subtree_is_recorded_not_fatal() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_file(&root.join("ok/f"), 100);
    write_file(&root.join("denied/f"), 50);
    let denied = root.join("denied");
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).expect("chmod 000");

    if fs::read_dir(&denied).is_ok() {
        // Running as root, where mode bits are advisory. Restore and skip
        // rather than assert something this process cannot make true.
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o755)).expect("restore");
        return;
    }

    let mut index = DirSizeIndex::with_policy(test_policy(DEFAULT_MAX_AGE, DEFAULT_NODE_MAX_AGE));
    let size = index.measure(root).expect("measure must not fail");
    let cached = index.measure(root).expect("cached measure");
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o755)).expect("restore");

    assert_eq!(size.bytes, 100, "the readable half is still measured");
    assert_eq!(size.unreadable, vec![denied.clone()]);
    assert!(
        !index.nodes.contains_key(denied.as_path()),
        "a refused directory is never cached, so the next refresh retries it"
    );
    assert!(cached.from_cache);
    assert_eq!(
        cached.unreadable, size.unreadable,
        "the refused subtree must survive the cache hit"
    );
}

/// The depth cap must report itself. A silently truncated total is worse than a
/// short one, because nothing downstream can tell it apart from a small tree.
#[test]
fn the_depth_cap_truncates_and_says_so() {
    let tmp = tempfile::tempdir().expect("tempdir");
    known_tree(tmp.path());

    let mut policy = always_refresh();
    policy.max_depth = 1;
    let mut index = DirSizeIndex::with_policy(policy);
    let size = index.measure(tmp.path()).expect("measure");

    assert!(size.truncated, "`a/deep` is below the cap");
    assert_eq!(size.bytes, 70, "f1 + f2 + f4; f3 sits under the cap");
}

/// `/` and `$HOME` are refused by construction, not by a caller remembering to
/// check. The refusal costs no syscall.
#[test]
fn default_policy_forbids_the_filesystem_root() {
    assert!(
        IndexPolicy::default()
            .forbidden_roots
            .contains(&PathBuf::from("/"))
    );

    let mut index = DirSizeIndex::new();
    let err = index.measure(Path::new("/")).expect_err("`/` is refused");

    assert!(matches!(err, SizeIndexError::ForbiddenRoot { .. }));
    assert_eq!(index.stats().refreshes, 0);
}

/// A forbidden root refuses its ANCESTORS too — walking `/Users` walks `$HOME`.
#[test]
fn a_forbidden_root_is_refused_before_any_walk() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    write_file(&home.join("project/f"), 10);

    let mut policy = always_refresh();
    policy.forbidden_roots = vec![home.clone()];
    let mut index = DirSizeIndex::with_policy(policy);

    assert!(matches!(
        index.measure(&home),
        Err(SizeIndexError::ForbiddenRoot { .. })
    ));
    assert!(
        matches!(
            index.measure(tmp.path()),
            Err(SizeIndexError::ForbiddenRoot { .. })
        ),
        "an ancestor of a forbidden root is forbidden too"
    );
    assert_eq!(
        index.stats().refreshes,
        0,
        "both refusals happen before any walk"
    );

    let inside = index.measure(&home.join("project")).expect("below is fine");
    assert_eq!(inside.bytes, 10);
}

/// A `..`-laced spelling names the same directory, so it must be refused the
/// same way. `Path::starts_with` compares components literally, so before the
/// guard resolved both sides this walked the forbidden root's own parent.
#[test]
fn a_dot_dot_path_into_a_forbidden_root_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    write_file(&home.join("project/f"), 10);

    let mut policy = always_refresh();
    policy.forbidden_roots = vec![home.clone()];
    let mut index = DirSizeIndex::with_policy(policy);

    let detour = home.join("project").join("..");
    assert!(
        matches!(
            index.measure(&detour),
            Err(SizeIndexError::ForbiddenRoot { .. })
        ),
        "`home/project/..` IS `home`"
    );

    let above = home.join("project").join("..").join("..");
    assert!(
        matches!(
            index.measure(&above),
            Err(SizeIndexError::ForbiddenRoot { .. })
        ),
        "`home/project/../..` is the forbidden root's parent"
    );

    assert_eq!(
        index.stats().refreshes,
        0,
        "neither spelling may reach a walk"
    );
}

/// The `canonicalize` fallback, tested directly. Every path-based test above
/// resolves through `canonicalize` instead, so this pure function is the only
/// part of the traversal guard nothing else reaches — and it is the part that
/// runs when `canonicalize` cannot (a missing or unreadable ancestor).
#[test]
fn lexical_normalize_folds_dot_and_dot_dot() {
    assert_eq!(
        lexical_normalize(Path::new("/a/b/../../c")),
        PathBuf::from("/c")
    );
    assert_eq!(
        lexical_normalize(Path::new("/a/../..")),
        PathBuf::from("/"),
        "popping past the root stops at the root"
    );
    assert_eq!(
        lexical_normalize(Path::new("/a/./b")),
        PathBuf::from("/a/b"),
        "a `.` segment is dropped"
    );
    assert_eq!(
        lexical_normalize(Path::new("/a/b/")),
        PathBuf::from("/a/b"),
        "a trailing slash changes nothing"
    );
    assert_eq!(
        lexical_normalize(Path::new("/a/b")),
        PathBuf::from("/a/b"),
        "a path with nothing to fold is returned unchanged"
    );
}

/// A cache hit must carry the walk's shortfalls forward. A cached figure that
/// reported itself complete when the walk behind it was truncated would be
/// indistinguishable from a genuinely small tree.
#[test]
fn a_cached_read_still_reports_truncation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    known_tree(tmp.path());

    let mut policy = test_policy(DEFAULT_MAX_AGE, DEFAULT_NODE_MAX_AGE);
    policy.max_depth = 1;
    let mut index = DirSizeIndex::with_policy(policy);

    let first = index.measure(tmp.path()).expect("first measure");
    assert!(first.truncated);
    assert!(!first.from_cache);

    let cached = index.measure(tmp.path()).expect("cached measure");

    assert!(cached.from_cache, "the second read must come from cache");
    assert!(cached.truncated, "truncation must survive the cache hit");
    assert_eq!(cached.bytes, first.bytes);
    assert_eq!(cached.unreadable, first.unreadable);
    assert_eq!(index.stats().cache_hits, 1);
}

/// `node_max_age` is a bound, so both sides of it are pinned. The cached node
/// here reports a byte count that is deliberately wrong, which is what tells the
/// two cases apart: reusing it yields the lie, re-reading yields the truth.
#[test]
fn the_node_backstop_bound_is_exact() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_file(&root.join("f"), 10);
    let mtime = fs::symlink_metadata(root)
        .expect("stat root")
        .modified()
        .expect("mtime");

    let planted = |read_at: Instant| DirNode {
        mtime: Some(mtime),
        own_bytes: 999,
        children: Vec::new(),
        read_at,
        sealed_dirs: 0,
    };

    let mut inside =
        DirSizeIndex::with_policy(test_policy(Duration::ZERO, Duration::from_secs(600)));
    inside
        .nodes
        .insert(Arc::from(root), planted(Instant::now()));
    let reused = inside.measure(root).expect("measure inside the bound");

    assert_eq!(reused.bytes, 999, "a node inside the bound is reused as-is");
    assert_eq!(inside.stats().directories_read, 0);
    assert_eq!(inside.stats().directories_revalidated, 1);

    let mut outside =
        DirSizeIndex::with_policy(test_policy(Duration::ZERO, Duration::from_millis(50)));
    let expired = Instant::now()
        .checked_sub(Duration::from_millis(60))
        .expect("the process started more than 60ms ago");
    outside.nodes.insert(Arc::from(root), planted(expired));
    let reread = outside.measure(root).expect("measure outside the bound");

    assert_eq!(reread.bytes, 10, "an expired node is re-read from disk");
    assert_eq!(outside.stats().directories_read, 1);
    assert_eq!(outside.stats().directories_revalidated, 0);
}

/// A file, or a path that is not there at all, is a refusal rather than a
/// zero — `dir_size_bytes` returns 0 for a missing directory, and that
/// ambiguity is exactly what a dashboard cannot render.
#[test]
fn a_file_path_is_not_a_directory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = tmp.path().join("f");
    write_file(&file, 10);

    let mut index = DirSizeIndex::with_policy(always_refresh());

    assert!(matches!(
        index.measure(&file),
        Err(SizeIndexError::NotADirectory { .. })
    ));
    assert!(matches!(
        index.measure(&tmp.path().join("missing")),
        Err(SizeIndexError::NotADirectory { .. })
    ));
}

/// A caller's own budget bounds ONE walk, below the policy ceiling (#6929).
///
/// Why: the ceiling is a fixed 30 seconds, so a cold refresh starting late in a
/// 30-second Disk survey ran past the survey, and the console's stdio transport
/// returned a 502 with no survey at all. A caller with 200 ms left must be able
/// to say so and get an answer inside it.
#[test]
fn a_caller_budget_bounds_the_walk_below_the_policy_ceiling() {
    let tmp = tempfile::tempdir().expect("tempdir");
    known_tree(tmp.path());

    // The policy still says 30 seconds; the caller says none is left.
    let mut index = DirSizeIndex::with_policy(always_refresh());
    assert_eq!(index.policy().walk_budget, DEFAULT_WALK_BUDGET);

    let started = Instant::now();
    let size = index
        .measure_within(tmp.path(), Some(Duration::ZERO))
        .expect("measure_within");

    assert!(
        size.truncated,
        "a walk the budget stopped must say so, not report a short total as a \
         complete one: {size:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the caller's budget, not the 30-second ceiling, bounded the walk: {:?}",
        started.elapsed()
    );
}

/// The per-call budget can only tighten the bound, never loosen it.
#[test]
fn the_policy_ceiling_still_caps_a_generous_caller_budget() {
    let tmp = tempfile::tempdir().expect("tempdir");
    known_tree(tmp.path());

    let mut policy = always_refresh();
    policy.walk_budget = Duration::ZERO;
    let mut index = DirSizeIndex::with_policy(policy);

    let size = index
        .measure_within(tmp.path(), Some(Duration::from_secs(600)))
        .expect("measure_within");

    assert!(
        size.truncated,
        "a caller asking for ten minutes still gets the policy's zero: {size:?}"
    );
}

/// A budget-exhausted partial is returned but never installed as the root
/// total (#6929).
///
/// Why: a walk the clock stopped covered whatever fraction the clock allowed.
/// Caching that as the root total would serve an arbitrary slice of the tree
/// for a whole `max_age` window, to a later reader that arrived with a full
/// budget included. A DEPTH-capped total is still cached — see
/// `a_cached_read_still_reports_truncation` — because it is deterministic, so
/// re-walking reproduces it exactly.
#[test]
fn a_budget_exhausted_partial_is_never_cached_as_the_root_total() {
    let tmp = tempfile::tempdir().expect("tempdir");
    known_tree(tmp.path());

    // A real cadence, so a cached record WOULD be served if one were stored.
    let mut index = DirSizeIndex::with_policy(test_policy(DEFAULT_MAX_AGE, DEFAULT_NODE_MAX_AGE));

    let partial = index
        .measure_within(tmp.path(), Some(Duration::ZERO))
        .expect("budgeted measure");
    assert!(partial.truncated, "{partial:?}");

    let full = index.measure(tmp.path()).expect("unbudgeted measure");
    assert!(
        !full.from_cache,
        "the partial must not have been cached, or this read would serve it: {full:?}"
    );
    assert_eq!(
        full.bytes, 100,
        "the full walk still reaches the whole tree"
    );
    assert!(!full.truncated, "{full:?}");
    assert_eq!(index.stats().cache_hits, 0);
}

/// The budget stops a walk that is inside ONE huge directory (#12218).
///
/// Why: the clock was read only between directories, so a single directory
/// with 584,263 entries held `tm doctor`'s 2-second size walk for over 70
/// seconds. Here one directory of 20,000 one-byte files is measured under a
/// 1 ms budget: listing it takes far longer than that, and the only clock read
/// before the fix happens before the listing starts, so the old walk returned
/// the full, untruncated total.
#[test]
fn the_budget_binds_inside_one_large_directory() {
    const FILES: u64 = 20_000;
    let tmp = tempfile::tempdir().expect("tempdir");
    for i in 0..FILES {
        fs::write(tmp.path().join(format!("f{i}")), b"x").expect("write file");
    }

    // A real node cadence, so a partial listing WOULD be reused if it were
    // stored as complete.
    let mut index = DirSizeIndex::with_policy(test_policy(DEFAULT_MAX_AGE, DEFAULT_NODE_MAX_AGE));
    let partial = index
        .measure_within(tmp.path(), Some(Duration::from_millis(1)))
        .expect("budgeted measure");
    assert!(
        partial.truncated,
        "the budget must stop the listing of one large directory: {partial:?}"
    );
    assert!(
        partial.bytes < FILES,
        "a cut listing reports a lower bound, not the whole: {partial:?}"
    );

    let full = index.measure(tmp.path()).expect("unbudgeted measure");
    assert_eq!(
        full.bytes, FILES,
        "the cut listing must not be reused as the directory's whole: {full:?}"
    );
    assert!(!full.truncated && !full.from_cache, "{full:?}");
}

/// `measure` is `measure_within(_, None)`, and an unbudgeted call is unchanged.
#[test]
fn no_caller_budget_leaves_the_policy_ceiling_standing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    known_tree(tmp.path());

    let mut index = DirSizeIndex::with_policy(always_refresh());
    let size = index
        .measure_within(tmp.path(), None)
        .expect("measure_within");

    assert_eq!(size.bytes, 100);
    assert!(!size.truncated, "{size:?}");
}

/// Sealing must not move the total, must shrink the map, and must leave a
/// re-survey of an unchanged tree free of `read_dir` calls.
#[test]
fn sealing_keeps_the_total_and_shrinks_the_index() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_file(&root.join("a/x/f"), 1);
    write_file(&root.join("a/y/f"), 2);
    for i in 0..5 {
        write_file(&root.join(format!("b/{i}/f")), 10);
    }

    let mut open = DirSizeIndex::with_policy(always_refresh());
    let mut sealed = DirSizeIndex::with_policy(sealing(3, DEFAULT_NODE_MAX_AGE));
    let exact = open.measure(root).expect("open").bytes;
    assert_eq!(exact, 53);
    assert_eq!(sealed.measure(root).expect("sealed").bytes, exact);
    assert_eq!(open.nodes.len(), 10, "root, a, a/x, a/y, b, b/0..4");
    assert_eq!(sealed.nodes.len(), 8, "a/x and a/y fold into a");
    assert_eq!(sealed.nodes[root.join("a").as_path()].sealed_dirs, 3);

    let before = sealed.stats();
    assert_eq!(sealed.measure(root).expect("again").bytes, exact);
    let after = sealed.stats();
    assert_eq!(
        after.directories_read, before.directories_read,
        "no re-read"
    );
    assert_eq!(
        after.directories_revalidated - before.directories_revalidated,
        8
    );
}

/// A subtree the walk did not see whole — here cut by the depth cap — is never
/// sealed, so a partial figure cannot be frozen as a subtree total.
#[test]
fn an_incomplete_subtree_is_never_sealed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_file(&root.join("a/b/f"), 7);

    let mut index = DirSizeIndex::with_policy(IndexPolicy {
        max_depth: 1,
        ..sealing(DEFAULT_SEAL_MAX_DIRS, DEFAULT_NODE_MAX_AGE)
    });
    assert!(index.measure(root).expect("measure").truncated);
    assert_eq!(sealed_count(&index), 0);
}

/// A sealed node re-reads its whole subtree once its own mtime moves; a change
/// deeper inside waits for the node backstop. That wait is the stated
/// tolerance of sealing, and with the backstop at zero it is gone.
#[test]
fn a_sealed_subtree_tracks_changes_within_the_node_backstop() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_file(&root.join("a/deep/f"), 10);

    let mut lazy = DirSizeIndex::with_policy(sealing(DEFAULT_SEAL_MAX_DIRS, DEFAULT_NODE_MAX_AGE));
    let mut eager = DirSizeIndex::with_policy(sealing(DEFAULT_SEAL_MAX_DIRS, Duration::ZERO));
    assert_eq!(lazy.measure(root).expect("lazy").bytes, 10);
    assert_eq!(eager.measure(root).expect("eager").bytes, 10);
    assert_eq!(lazy.nodes.len(), 1, "the whole tree is one sealed node");

    // Past one-second mtime resolution, as in the incremental test above.
    std::thread::sleep(Duration::from_millis(1100));
    write_file(&root.join("a/deep/g"), 5);
    assert_eq!(
        lazy.measure(root).expect("lazy deep").bytes,
        10,
        "inside the backstop"
    );
    assert_eq!(eager.measure(root).expect("eager deep").bytes, 15);

    write_file(&root.join("top"), 1);
    assert_eq!(
        lazy.measure(root).expect("lazy top").bytes,
        16,
        "top mtime moved"
    );
}

/// Regression: a deleted subtree's nodes outlived it whenever the walk was
/// truncated, because only a complete walk swept the map — and on a large
/// fleet the budget truncates every walk.
#[test]
fn a_deleted_subtree_is_pruned_even_when_the_walk_is_truncated() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write_file(&root.join("a/deep/inner/f"), 10);
    // Always deeper than the cap, so every walk of `root` is truncated.
    write_file(&root.join("z/1/2/3/f"), 1);

    let mut index = DirSizeIndex::with_policy(IndexPolicy {
        max_depth: 3,
        ..test_policy(Duration::ZERO, Duration::ZERO)
    });
    assert!(index.measure(root).expect("first").truncated);
    assert!(
        index
            .nodes
            .contains_key(root.join("a/deep/inner").as_path())
    );

    fs::remove_dir_all(root.join("a/deep")).expect("remove a/deep");
    let size = index.measure(root).expect("second");
    assert!(size.truncated, "the walk is still truncated");
    assert!(!index.nodes.contains_key(root.join("a/deep").as_path()));
    assert!(
        !index
            .nodes
            .contains_key(root.join("a/deep/inner").as_path())
    );
}

/// Regression: measuring a root that has been deleted refused it but kept its
/// cached subtree for the daemon's lifetime.
#[test]
fn a_vanished_root_drops_its_cached_subtree() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let wt = tmp.path().join("wt");
    write_file(&wt.join("src/f"), 3);

    let mut index = DirSizeIndex::with_policy(always_refresh());
    assert_eq!(index.measure(&wt).expect("measure").bytes, 3);
    fs::remove_dir_all(&wt).expect("remove wt");

    assert!(matches!(
        index.measure(&wt),
        Err(SizeIndexError::NotADirectory { .. })
    ));
    assert!(
        index.nodes.keys().all(|p| !p.starts_with(&wt)),
        "no orphan nodes"
    );
}

/// Regression (#13915): a re-read the deadline cut kept only the children it
/// reached, so the subtrees of the rest were no longer linked from `D` and
/// `prune_subtree` could never reach them once they were deleted.
///
/// The subdirectories are created before the 20,000 files, and there are
/// eight of them, so a 1 ms cut misses at least one under hash order (APFS,
/// ext4) and under newest-first order (tmpfs).
#[test]
fn a_cut_re_read_keeps_unreached_children_reachable_for_pruning() {
    const FILES: u64 = 20_000;
    const SUBDIRS: usize = 8;
    let tmp = tempfile::tempdir().expect("tempdir");
    let d = tmp.path();
    for i in 0..SUBDIRS {
        write_file(&d.join(format!("s{i}/inner/f")), 1);
    }
    for i in 0..FILES {
        fs::write(d.join(format!("f{i}")), b"x").expect("write file");
    }

    // Node backstop at zero, so the second walk re-reads `d` instead of
    // revalidating it.
    let mut index = DirSizeIndex::with_policy(test_policy(Duration::ZERO, Duration::ZERO));
    let full = index.measure(d).expect("full measure");
    assert_eq!(full.bytes, FILES + SUBDIRS as u64);
    assert!(index.nodes.contains_key(d.join("s0/inner").as_path()));

    let partial = index
        .measure_within(d, Some(Duration::from_millis(1)))
        .expect("budgeted measure");
    assert!(partial.truncated, "{partial:?}");
    assert!(
        index.nodes[d].mtime.is_none(),
        "the re-read of `d` itself must be the one the deadline cut"
    );

    for i in 0..SUBDIRS {
        fs::remove_dir_all(d.join(format!("s{i}"))).expect("remove subdir");
    }
    let after = index.measure(d).expect("measure after delete");
    assert_eq!(after.bytes, FILES, "{after:?}");
    assert!(!after.truncated, "{after:?}");
    let orphans: Vec<&Arc<Path>> = index
        .nodes
        .keys()
        .filter(|p| ***p != *d && p.starts_with(d))
        .collect();
    assert!(orphans.is_empty(), "orphan nodes under `d`: {orphans:?}");
}

/// Each directory's full path is held once, as its node key: a child is stored
/// as its bare name and found again by joining it onto the parent's key. A
/// child stored as an absolute path would hold every path twice — the
/// 2026-12-20 heap profile measured that at about 2.1 GB on 4.2M directories.
#[test]
fn a_child_is_held_as_its_name_not_a_second_full_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    known_tree(tmp.path());

    let mut index = DirSizeIndex::with_policy(always_refresh());
    assert_eq!(index.measure(tmp.path()).expect("measure").bytes, 100);

    let mut children = 0;
    for (dir, node) in &index.nodes {
        for child in &node.children {
            let name: &std::ffi::OsStr = child.as_ref();
            assert_eq!(
                Path::new(name).components().count(),
                1,
                "a child of {dir:?} is stored as more than its name: {name:?}"
            );
            assert!(
                index.nodes.contains_key(dir.join(name).as_path()),
                "the child {name:?} of {dir:?} must resolve to its own node"
            );
            children += 1;
        }
    }
    assert_eq!(
        children, 3,
        "a, a/deep and b are the tree's child directories"
    );
}

/// 🔴 REGRESSION (#13915, criterion 1): a walk over a tree larger than the
/// configured entry cap leaves the index at or under the cap, and the total is
/// still exact — the cap costs re-reads, never bytes.
///
/// Fails on 1bc62eb1c2, which has no entry cap: the index keeps one node per
/// directory, 42 here.
#[test]
fn a_walk_over_a_tree_larger_than_the_cap_leaves_the_index_at_the_cap() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let exact = wide_tree(root, 40);

    let mut index = DirSizeIndex::with_policy(capped(8));
    for pass in 0..3 {
        let size = index.measure(root).expect("measure");
        assert_eq!(
            size.bytes, exact,
            "pass {pass}: the cap must not cost bytes"
        );
        assert!(
            !size.truncated,
            "pass {pass}: an exact total is not truncated"
        );
        assert!(
            index.nodes.len() <= 8,
            "pass {pass}: {} entries exceed the cap of 8",
            index.nodes.len()
        );
    }

    // A deletion after a capped walk still drops out of the total.
    fs::remove_dir_all(root.join("wide/7")).expect("remove");
    assert_eq!(index.measure(root).expect("after delete").bytes, exact - 3);
    assert!(index.nodes.len() <= 8);
}

/// 🔴 REGRESSION (#13915): the entries a capped walk keeps are each reachable
/// from their parent's node, so a later prune of a deleted parent can still
/// find them — the cap never leaves an orphan behind.
///
/// Fails on 1bc62eb1c2 for the same reason as the test above: no cap.
#[test]
fn a_capped_index_keeps_no_entry_its_parent_does_not_link() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    for i in 0..6 {
        write_file(&root.join(format!("a/{i}/x/f")), 1);
        write_file(&root.join(format!("b/{i}/f")), 2);
    }

    let mut index = DirSizeIndex::with_policy(capped(10));
    assert_eq!(index.measure(root).expect("measure").bytes, 18);
    assert!(index.nodes.len() <= 10, "{} entries", index.nodes.len());
    for dir in index.nodes.keys() {
        if dir.as_ref() == root {
            continue;
        }
        let parent = dir.parent().expect("a non-root entry has a parent");
        let name = dir.file_name().expect("a non-root entry has a name");
        let linked = index
            .nodes
            .get(parent)
            .is_some_and(|node| node.children.iter().any(|c| &**c == name));
        assert!(linked, "{dir:?} is kept but its parent does not link it");
    }
}
