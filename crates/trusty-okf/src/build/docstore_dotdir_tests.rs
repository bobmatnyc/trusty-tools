//! #12719: the doc-store walk prunes dot-directories instead of entering
//! them and dropping each file afterwards.
//!
//! Why: a real root with a large `.claude/worktrees` tree took over an hour
//! because the walker read every hidden directory before the per-file rule
//! discarded its files.
//! What: proves a dot-directory below the root is never entered, that the
//! ingested set is unchanged, and that a dot-named root is still walked.
//! Test: the tests in this file.

use super::*;

/// Write `files` under `root`, creating parents.
fn seed_at(root: &Path, files: &[(&str, &[u8])]) {
    for (rel, bytes) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, bytes).expect("write");
    }
}

fn names(patterns: &[&str]) -> Vec<String> {
    patterns.iter().map(|p| p.to_string()).collect()
}

/// Why (#12719): the slow part was the walker ENTERING dot-directories.
/// What: an exclude list counts only the names the walker visits, so a
/// `node_modules` or `*.log` inside a dot-directory shows up in
/// `excluded_dirs`/`excluded_files` only if the walk went inside it. The
/// counts must reflect the visible tree alone.
/// Test: itself.
#[test]
fn a_dot_directory_below_the_root_is_never_entered() {
    let tmp = tempfile::tempdir().expect("tmp");
    seed_at(
        tmp.path(),
        &[
            ("keep.md", b"keep"),
            ("node_modules/a.md", b"vendored"),
            ("sub/run.log", b"log"),
            (".cache/node_modules/b.md", b"hidden vendored"),
            (".cache/run.log", b"hidden log"),
            ("sub/.git/objects/c.log", b"hidden nested log"),
        ],
    );
    let policy = DocStorePolicy::new(vec![tmp.path().canonicalize().expect("canon")]);
    let out = scan_excluding(
        tmp.path(),
        &[],
        true,
        DEFAULT_CHUNK_CHARS,
        &policy,
        &names(&["node_modules", "*.log"]),
    )
    .expect("scan");
    let ids: Vec<&str> = out.items.iter().map(|i| i.item_id.as_str()).collect();
    assert_eq!(ids, vec!["keep.md"]);
    assert_eq!(
        (out.excluded_dirs, out.excluded_files),
        (1, 1),
        "only the visible node_modules and sub/run.log were visited"
    );
}

/// Why (#12719): pruning must not change what is ingested.
/// What: a tree with dotfiles at every depth, dot-directories nested in
/// normal ones, and normal files; the ingested ids are exactly the normal
/// files, with no skip or error counted for anything hidden.
/// Test: itself.
#[test]
fn dot_pruning_keeps_the_ingested_set() {
    let tmp = tempfile::tempdir().expect("tmp");
    seed_at(
        tmp.path(),
        &[
            ("a.md", b"alpha"),
            (".top.md", b"hidden file"),
            (".hidden/b.md", b"hidden dir"),
            (".hidden/deep/c.png", b"hidden binary"),
            ("notes/d.txt", b"delta"),
            ("notes/.draft.md", b"hidden file"),
            ("notes/.obsidian/e.json", b"{}"),
            ("notes/deep/f.md", b"foxtrot"),
            ("notes/deep/.x/g.md", b"hidden"),
        ],
    );
    let policy = DocStorePolicy::new(vec![tmp.path().canonicalize().expect("canon")]);
    let out = scan(tmp.path(), &[], true, DEFAULT_CHUNK_CHARS, &policy).expect("scan");
    let ids: Vec<&str> = out.items.iter().map(|i| i.item_id.as_str()).collect();
    assert_eq!(ids, vec!["a.md", "notes/d.txt", "notes/deep/f.md"]);
    assert_eq!(
        out.skipped_extension, 0,
        "no hidden file reached the filter"
    );
    assert!(out.skipped_binary.is_empty() && out.errors.is_empty());
}

/// Why (#12719): the prune applies BELOW the root; a root whose own name
/// starts with '.' is what the operator asked for.
/// What: scans a `.docs` root and gets its normal files, not its dot-dirs.
/// Test: itself.
#[test]
fn a_dot_named_root_is_still_walked() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join(".docs");
    seed_at(
        &root,
        &[
            ("a.md", b"alpha"),
            ("sub/b.md", b"beta"),
            (".x/c.md", b"no"),
        ],
    );
    let policy = DocStorePolicy::new(vec![root.canonicalize().expect("canon")]);
    let out = scan(&root, &[], true, DEFAULT_CHUNK_CHARS, &policy).expect("scan");
    let ids: Vec<&str> = out.items.iter().map(|i| i.item_id.as_str()).collect();
    assert_eq!(ids, vec!["a.md", "sub/b.md"]);
}
