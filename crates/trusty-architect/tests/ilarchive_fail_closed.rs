//! #12294 W3e-2: the il-archive departures that fail closed.
//!
//! The script reads an unreadable palace file or `archive.jsonl` as absent
//! and goes on (routing items to the wrong palace and deleting them, or
//! reporting an empty archive as success). The port stops with exit 1 and
//! writes nothing. Each world comes from a recorded golden case.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::ilarchive::cli::{Deps, run};

const NOW: f64 = 1_792_216_800.0;

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    w: String,
    env: Vec<(String, String)>,
}

fn world(case: &str) -> World {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ilarchive/golden.json");
    let g: Value =
        serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json");
    let c = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == case)
        .expect("case")
        .clone();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    let w = root.to_string_lossy().into_owned();
    for (rel, text) in c["files"].as_object().expect("files") {
        let f = root.join(rel);
        std::fs::create_dir_all(f.parent().expect("parent")).expect("mkdir");
        std::fs::write(&f, text.as_str().expect("text").replace("<W>", &w)).expect("write");
    }
    let env = c["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", &w)))
        .collect();
    World {
        _dir: dir,
        root,
        w,
        env,
    }
}

fn go(wd: &World, args: &[&str], checkout: Option<&Path>) -> trusty_architect::spec_drift::Outcome {
    let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let deps = Deps {
        clock: Arc::new(FakeClock::new(NOW)),
        env: &lookup,
        environ: &wd.env,
        checkout,
        cwd: &wd.root,
    };
    let args: Vec<String> = args.iter().map(|a| a.replace("<W>", &wd.w)).collect();
    run(&args, &deps)
}

fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("dir").flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push((p.clone(), std::fs::read(&p).expect("read")));
            }
        }
    }
    out.sort();
    out
}

/// Why: #12294: an unreadable palace file must not route items to the Architect's palace.
/// What: `projects/proj.md` is a directory; `dashboard prune` exits 1 naming it,
/// with no memory write and no file changed.
/// Test: this test.
#[test]
fn an_unreadable_palace_file_stops_dashboard_prune() {
    let wd = world("dashboard-prune");
    let proj = wd.root.join("projects/proj.md");
    std::fs::remove_file(&proj).expect("rm");
    std::fs::create_dir(&proj).expect("mkdir");
    let before = snapshot(&wd.root);
    let out = go(
        &wd,
        &["--projects-dir", "<W>/projects", "dashboard", "prune"],
        None,
    );
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(out.stderr.contains("projects/proj.md"), "{}", out.stderr);
    assert_eq!(snapshot(&wd.root), before);
}

/// Why: #12294: the ledger's palace file is read under the same rule.
/// What: `pm-ledger prune` with an unreadable `proj.md` exits 1; no note is
/// written and every picked line stays in `archive.jsonl`.
/// Test: this test.
#[test]
fn an_unreadable_palace_file_stops_pm_ledger_prune() {
    let wd = world("pm-ledger-archives-old-lines");
    let proj = wd.root.join("projects/proj.md");
    std::fs::remove_file(&proj).expect("rm");
    std::fs::create_dir(&proj).expect("mkdir");
    let args = [
        "--projects-dir",
        "<W>/projects",
        "pm-ledger",
        "prune",
        "--project",
        "<W>/proj",
    ];
    let out = go(&wd, &args, None);
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(!wd.root.join("mem.log").exists());
    // The lock's reconcile pass (as the script's) may drop an uncommitted line;
    // every picked line is still there.
    let after =
        std::fs::read_to_string(wd.root.join("proj/.trusty-mpm/datg/archive.jsonl")).expect("read");
    for id in ["px-D01", "px-T03", "px-D06"] {
        assert!(after.contains(id), "{id} left archive.jsonl");
    }
    assert!(
        !wd.root
            .join("proj/.trusty-mpm/datg/archive-202610.jsonl")
            .exists()
    );
}

/// Why: #12294: an archive that exists but cannot be read is not an empty archive.
/// What: `archive.jsonl` is a directory; `pm-ledger prune` exits 1 and writes no memory note.
/// Test: this test.
#[test]
fn an_unreadable_archive_fails_closed() {
    let wd = world("pm-ledger-archives-old-lines");
    let ap = wd.root.join("proj/.trusty-mpm/datg/archive.jsonl");
    std::fs::remove_file(&ap).expect("rm");
    std::fs::create_dir(&ap).expect("mkdir");
    let args = [
        "--projects-dir",
        "<W>/projects",
        "pm-ledger",
        "prune",
        "--project",
        "<W>/proj",
    ];
    let out = go(&wd, &args, None);
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(out.stderr.contains("archive.jsonl"), "{}", out.stderr);
    assert!(!wd.root.join("mem.log").exists());
}

/// Why: #12294: an item id that is not a string stops the run before any write.
/// What: an old archive line with `"id": 7` exits 1; no note, no file moved.
/// Test: this test.
#[test]
fn a_non_string_archive_id_stops_before_any_write() {
    let wd = world("pm-ledger-archives-old-lines");
    let ap = wd.root.join("proj/.trusty-mpm/datg/archive.jsonl");
    let line =
        r#"{"kind":"item","closed_at":"2026-10-01T10:00Z","cv":1,"item":{"id":7,"title":"t"}}"#;
    std::fs::write(&ap, format!("{line}\n")).expect("write");
    let args = [
        "--projects-dir",
        "<W>/projects",
        "pm-ledger",
        "prune",
        "--project",
        "<W>/proj",
    ];
    let out = go(&wd, &args, None);
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(!wd.root.join("mem.log").exists());
    assert_eq!(
        std::fs::read_to_string(&ap).expect("read"),
        format!("{line}\n")
    );
}

/// Why: #12294: a default path needs a checkout; without one the run refuses.
/// What: no `--projects-dir` and no checkout exits 1 naming the option, nothing written.
/// Test: this test.
#[test]
fn no_checkout_and_no_projects_dir_refuses() {
    let wd = world("pm-ledger-archives-old-lines");
    let before = snapshot(&wd.root);
    let out = go(&wd, &["pm-ledger", "prune", "--project", "<W>/proj"], None);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("(or pass --projects-dir)"),
        "{}",
        out.stderr
    );
    assert_eq!(snapshot(&wd.root), before);
    let ok = go(
        &wd,
        &["pm-ledger", "prune", "--project", "<W>/proj", "--dry-run"],
        Some(&wd.root),
    );
    assert_eq!(ok.code, 0, "{}", ok.stderr);
}

/// Why: #12294: an item leaves the store only after its own note is written,
/// even when its `created` holds a line break inside the first 10 characters.
/// What: five same-palace items in two notes, the first with `created`
/// `"2026-10-1\n"`; the second note write fails. Exit 1, and the item of the
/// failed note is still in the store.
/// Test: this test.
#[test]
fn an_item_whose_note_failed_is_never_deleted() {
    let wd = world("dashboard-prune");
    let items = wd.root.join("oq/items");
    for e in std::fs::read_dir(&items).expect("items").flatten() {
        std::fs::remove_file(e.path()).expect("rm");
    }
    // The first note succeeds and logs; every later one fails.
    std::fs::write(
        wd.root.join("mem.sh"),
        format!(
            "if [ -f {w}/mem.log ]; then echo refused >&2; exit 3; fi\necho ok >> {w}/mem.log\necho drawer-1\n",
            w = wd.w
        ),
    )
    .expect("mem.sh");
    for (i, created) in [
        "2026-10-1\n",
        "2026-09-02",
        "2026-09-03",
        "2026-09-04",
        "2026-09-05",
    ]
    .into_iter()
    .enumerate()
    {
        let doc = serde_json::json!({
            "created": created,
            "done_at": "2026-10-01T00:00:00Z",
            "session": "tm-architect",
            "status": "done",
            "title": "t".repeat(1950),
            "version": 1,
        });
        std::fs::write(items.join(format!("B{}.json", i + 1)), doc.to_string()).expect("item");
    }
    let out = go(
        &wd,
        &["--projects-dir", "<W>/projects", "dashboard", "prune"],
        None,
    );
    assert_eq!(out.code, 1, "{}{}", out.stdout, out.stderr);
    assert!(out.stdout.contains("5 items in 2 notes"), "{}", out.stdout);
    assert!(
        items.join("B5.json").exists(),
        "B5 was deleted before its note was written: {}{}",
        out.stdout,
        out.stderr
    );
    for i in 1..=4 {
        assert!(!items.join(format!("B{i}.json")).exists(), "B{i} kept");
    }
}
