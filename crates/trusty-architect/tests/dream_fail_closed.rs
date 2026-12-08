//! #12285: the dream digest fails closed on an input it cannot read.
//!
//! `dream_catchup.py` raises when a transcript or `pruned.jsonl` exists but
//! cannot be opened, so the run exits 1, writes no digest and the dream log
//! does not advance. A missing transcripts directory or pruned log is no
//! input, as `glob` and `os.path.exists` read it. The tests drive
//! `dream_cli::run` only, so they compile against the pre-fix source too.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use trusty_architect::FakeClock;
use trusty_architect::briefs::dream::last_logged;
use trusty_architect::briefs::dream_cli::{Options, run};
use trusty_architect::writers::Outcome;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/briefs")
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

/// A temp copy of the fixture transcripts and store, with the paths `run` takes.
struct Rig {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    transcripts: PathBuf,
    store: PathBuf,
    out: PathBuf,
}

fn rig() -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    copy_tree(&fixtures().join("transcripts"), &root.join("transcripts"));
    copy_tree(&fixtures().join("store"), &root.join("store"));
    Rig {
        transcripts: root.join("transcripts"),
        store: root.join("store/owner-queue"),
        out: root.join("out"),
        root,
        _tmp: tmp,
    }
}

fn dream(r: &Rig, transcripts: &Path) -> Outcome {
    std::fs::create_dir_all(r.root.join("arch")).unwrap();
    let args: Vec<String> = [
        "--since",
        "2026-11-22T00:00:00Z",
        "--out",
        &r.out.to_string_lossy(),
        "--root",
        &r.store.to_string_lossy(),
        "--transcripts",
        &transcripts.to_string_lossy(),
        "--log",
        &r.root.join("dream-log.md").to_string_lossy(),
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    run(
        &args,
        &Options {
            checkout: Some(r.root.join("arch")),
            environ: vec![("TZ".to_owned(), "America/Chicago".to_owned())],
            clock: Arc::new(FakeClock::new(1_796_007_600.0)),
        },
    )
}

/// chmod 000, and proof the file really is unreadable to this process.
fn lock_out(path: &Path) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(
        std::fs::read(path).is_err(),
        "{} stays readable after chmod 000 (running as root?)",
        path.display()
    );
}

fn assert_failed_closed(r: &Rig, out: &Outcome, path: &Path) {
    assert_eq!(
        out.code, 1,
        "stdout {:?} stderr {:?}",
        out.stdout, out.stderr
    );
    assert_eq!(out.stdout, "");
    assert_eq!(
        out.stderr,
        format!(
            "PermissionError: [Errno 13] Permission denied: '{}'\n",
            path.display()
        )
    );
    let written = std::fs::read_dir(&r.out).map_or(0, |d| d.count());
    assert_eq!(written, 0, "a digest was written despite the failed read");
}

#[test]
fn dream_cli_fails_closed_on_unreadable_transcript() {
    let r = rig();
    let a = r.transcripts.join("a.jsonl");
    lock_out(&a);
    let out = dream(&r, &r.transcripts);
    assert_failed_closed(&r, &out, &a);
}

#[test]
fn dream_cli_fails_closed_on_unreadable_pruned_log() {
    let r = rig();
    let pruned = r.root.join("store/owner-queue-archive/pruned.jsonl");
    lock_out(&pruned);
    let out = dream(&r, &r.transcripts);
    assert_failed_closed(&r, &out, &pruned);
}

#[test]
fn dream_cli_reads_missing_transcripts_and_pruned_log_as_empty() {
    let r = rig();
    std::fs::remove_dir_all(r.root.join("store/owner-queue-archive")).unwrap();
    let out = dream(&r, &r.root.join("no-such-dir"));
    assert_eq!(out.code, 0, "stderr {:?}", out.stderr);
    assert!(
        out.stdout.contains(" prompts=0 dropped_cred=0 "),
        "{}",
        out.stdout
    );
    assert_eq!(std::fs::read_dir(&r.out).unwrap().count(), 1);
    let empty = r.root.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let out = dream(&r, &empty);
    assert_eq!(out.code, 0, "stderr {:?}", out.stderr);
    assert!(
        out.stdout.contains(" prompts=0 dropped_cred=0 "),
        "{}",
        out.stdout
    );
}

#[test]
fn last_logged_never_panics_on_multibyte_heads() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("dream-log.md");
    let valid = "2026-11-19T23:59Z";
    let mut text = format!("{valid} earlier\n");
    // A two- and a three-byte character over every byte offset of a head.
    for ch in ["\u{e9}", "\u{20ac}"] {
        for k in 0..=valid.len() - ch.len() {
            text.push_str(&format!(
                "{}{ch}{} x\n",
                &valid[..k],
                &valid[k + ch.len()..]
            ));
        }
    }
    text.push_str("\u{e9}\n2026-11-20T10:\u{e9}Z\n");
    std::fs::write(&log, text).unwrap();
    // 2026-11-19T23:59:00Z: only the ASCII head parses.
    assert_eq!(last_logged(&log), Some(1_795_132_740.0));
}
