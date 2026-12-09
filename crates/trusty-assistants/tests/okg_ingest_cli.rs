//! `ta okg ingest` against the built binary (#12453).
//!
//! Why: the verb seeds an assistant's own `<home>/okg` from a document root
//! with no model turn; the root must only be read, excluded trees must stay
//! out, and a rerun must add nothing. Every run is under a temporary `$HOME`
//! and reads synthetic files only.
//! Test: this file IS the test.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tempfile::TempDir;

const INSTANCE: &str = "assistant";

/// A temporary `$HOME` with one instance and a document root at `<home>/docs`.
///
/// The root holds six text files to ingest, two `requirements*.txt` lists and
/// three vendored directories whose files carry `VENDORED-MARKER`.
fn fixture() -> TempDir {
    let home = tempfile::tempdir().expect("home");
    let inst = instance_dir(&home);
    std::fs::create_dir_all(&inst).expect("instance");
    std::fs::write(inst.join("instructions.md"), "You help.\n").expect("instructions");
    let docs = home.path().join("docs");
    let files: &[(&str, &str)] = &[
        ("a.md", "KEEP-MARKER a"),
        ("b.md", "KEEP-MARKER b"),
        ("c.txt", "KEEP-MARKER c"),
        ("notes/d.md", "KEEP-MARKER d"),
        ("notes/e.md", "KEEP-MARKER e"),
        ("notes/deep/f.md", "KEEP-MARKER f"),
        ("requirements.txt", "VENDORED-MARKER pkg==1"),
        ("tools/requirements-dev.txt", "VENDORED-MARKER pkg==2"),
        ("node_modules/pkg/README.md", "VENDORED-MARKER js"),
        ("notes/__pycache__/x.md", "VENDORED-MARKER pyc"),
        ("venv/lib/site-packages/y/README.md", "VENDORED-MARKER py"),
    ];
    for (rel, body) in files {
        let path = docs.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(&path, body).expect("file");
    }
    home
}

fn instance_dir(home: &TempDir) -> PathBuf {
    home.path().join("trusty-agents").join(INSTANCE)
}

fn okg_dir(home: &TempDir) -> PathBuf {
    instance_dir(home).join("okg")
}

/// `ta okg ingest assistant --root <root> --source-id docs <extra…>`.
fn ingest(home: &TempDir, root: &Path, extra: &[&str]) -> std::process::Output {
    let data = home.path().join("data");
    common::ta(home)
        .args(["okg", "ingest", INSTANCE, "--root"])
        .arg(root)
        .args(["--source-id", "docs"])
        .args(extra)
        .env("TRUSTY_DATA_DIR_OVERRIDE", data)
        .output()
        .expect("run ta")
}

const EXCLUDES: &[&str] = &[
    "--exclude",
    "requirements*.txt",
    "--exclude",
    "__pycache__",
    "--exclude",
    "node_modules",
    "--exclude",
    "site-packages",
];

/// Every entry under `root`: relative path to (is_dir, length, mtime, sha256).
fn snapshot(root: &Path) -> BTreeMap<String, (bool, u64, std::time::SystemTime, String)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            let meta = std::fs::symlink_metadata(&path).expect("meta");
            let rel = path.strip_prefix(root).expect("rel").display().to_string();
            let hash = if meta.is_file() {
                format!("{:x}", Sha256::digest(std::fs::read(&path).expect("read")))
            } else {
                String::new()
            };
            let mtime = meta.modified().expect("mtime");
            out.insert(rel, (meta.is_dir(), meta.len(), mtime, hash));
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    out
}

/// Every file body under `root`, concatenated.
fn all_text(root: &Path) -> String {
    snapshot(root)
        .keys()
        .map(|rel| root.join(rel))
        .filter(|p| p.is_file())
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Why (#12453): the verb's whole contract in one run pair — the first run
/// ingests the six kept files into `<home>/okg`, excluded names stay out, the
/// rerun reports 0 new, and the document root is byte- and mtime-identical.
/// Test: itself.
#[test]
fn ingest_seeds_the_okg_then_reruns_with_nothing_new() {
    let home = fixture();
    let docs = home.path().join("docs");
    let before = snapshot(&docs);

    let first = ingest(&home, &docs, EXCLUDES);
    let stdout = String::from_utf8_lossy(&first.stdout);
    let stderr = String::from_utf8_lossy(&first.stderr);
    assert!(first.status.success(), "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        stdout.contains("files: scanned=6 excluded=2 excluded_dirs=3 skipped_extension=0"),
        "{stdout}"
    );
    assert!(
        stdout.contains("items: new=6 changed=0 unchanged=0"),
        "{stdout}"
    );
    assert!(!stdout.contains("KEEP-MARKER"), "no content is printed");

    let store = all_text(&okg_dir(&home));
    assert_eq!(store.matches("KEEP-MARKER").count(), 6, "{store}");
    assert!(!store.contains("VENDORED-MARKER"), "{store}");

    let second = ingest(&home, &docs, EXCLUDES);
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert!(second.status.success(), "{stdout}");
    assert!(
        stdout.contains("items: new=0 changed=0 unchanged=6"),
        "{stdout}"
    );

    assert_eq!(before, snapshot(&docs), "the document root was only read");
}

/// Why (#12453): a refused run must leave the assistant's store untouched.
/// What: a root outside `[okg] docstore_roots` (default `$HOME`), a root
/// that contains the okg directory, a missing root and a path-shaped exclude
/// each fail non-zero with their own reason, and `<home>/okg` never appears.
/// Test: itself.
#[test]
fn refused_runs_fail_and_write_nothing() {
    let home = fixture();
    let outside = tempfile::tempdir().expect("outside");
    std::fs::write(outside.path().join("a.md"), "x").expect("outside file");
    let overlap = home.path().join("trusty-agents");
    let missing = home.path().join("no-such-root");
    let docs = home.path().join("docs");
    let cases: [(&Path, &[&str], &str); 4] = [
        (
            outside.path(),
            &[],
            "outside every configured doc-store root",
        ),
        (&overlap, &[], "overlaps the assistant's okg directory"),
        (&missing, &[], "cannot be resolved"),
        (&docs, &["--exclude", "notes/deep"], "exclude pattern"),
    ];
    for (root, extra, reason) in cases {
        let out = ingest(&home, root, extra);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{reason}: {stderr}");
        assert!(stderr.contains(reason), "{reason}: {stderr}");
        assert!(!okg_dir(&home).exists(), "{reason}: okg was written");
    }
}

/// Why (#12453): this release has no undo verb; the help says how to undo.
/// Test: itself.
#[test]
fn ingest_help_names_the_copy_and_restore_undo() {
    let home = fixture();
    let out = common::ta(&home)
        .args(["okg", "ingest", "--help"])
        .output()
        .expect("run ta");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(
        stdout.contains("copy the assistant's okg directory"),
        "{stdout}"
    );
    assert!(stdout.contains("restore that copy"), "{stdout}");
    assert!(stdout.contains("--exclude"), "{stdout}");
}

/// Why (#12746): a run with failed or unreadable items exited 0 and named
/// none of them, so the operator could not find what to fix.
/// What: `a b.md` and `a-b.md` slug to one concept path and are both refused
/// as `collision`; `big.md` is over the scan's byte limit and is unreadable
/// as `too_large`. Each is named on stderr by its path relative to the root,
/// with its reason kind and no content; the count lines keep their format;
/// the run exits 3 because an item failed.
/// Test: itself.
#[test]
fn failed_and_unreadable_items_are_named_and_the_run_exits_3() {
    let home = fixture();
    let root = home.path().join("mixed");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::write(root.join("ok.md"), "KEEP-MARKER ok").expect("ok");
    std::fs::write(root.join("a b.md"), "FAIL-MARKER one").expect("collide 1");
    std::fs::write(root.join("a-b.md"), "FAIL-MARKER two").expect("collide 2");
    let big = vec![b'x'; 8 * 1024 * 1024 + 1];
    std::fs::write(root.join("big.md"), big).expect("big");

    let out = ingest(&home, &root, &[]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let context = format!("stdout: {stdout}\nstderr: {stderr}");
    assert_eq!(out.status.code(), Some(3), "{context}");
    assert!(
        stdout.contains("skipped_binary=0 unreadable=1\n"),
        "{context}"
    );
    assert!(stdout.contains("missing=0 failed=2"), "{context}");
    for line in [
        "okg ingest: failed: a b.md (collision)",
        "okg ingest: failed: a-b.md (collision)",
        "okg ingest: unreadable: big.md (too_large)",
    ] {
        assert!(stderr.lines().any(|l| l == line), "{line}\n{context}");
    }
    assert!(!stderr.contains("FAIL-MARKER"), "no content: {context}");
    let root_text = root.display().to_string();
    assert!(!stderr.contains(&root_text), "relative paths: {context}");
}
