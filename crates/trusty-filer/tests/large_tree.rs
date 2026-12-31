//! A large tree through plan, apply, load and undo (#14734).
//!
//! What: a test binary of its own, so that the memory figure has no other test
//! in it. The figures are printed (`--nocapture`) and kept in
//! `large-tree.json` in cargo's temp folder for integration tests. Only the
//! file counts and a wide bound are asserted, since the figures depend on the
//! machine.

use std::path::Path;
use std::time::{Duration, Instant};

use trusty_filer::{Job, Match, Op, Organize, Receipt, Rule, Scope, SkipReason, apply, plan, undo};

const FILES: usize = 20_000;
/// Every fourth file is a `pdf` and every fourth a `txt`; both have a rule.
const MOVED: usize = FILES / 2;
/// Against a hang or a quadratic step, not a performance target.
const MAX_TIME: Duration = Duration::from_secs(300);
const MAX_KIB: u64 = 1024 * 1024;

/// Memory of this process in KiB: the peak on Linux, the current value on
/// macOS. `None` when the system gives no answer.
fn memory_kib() -> Option<u64> {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        let line = status.lines().find(|l| l.starts_with("VmHWM:"))?;
        return line.split_whitespace().nth(1)?.parse().ok();
    }
    let pid = std::process::id().to_string();
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    String::from_utf8(out.stdout).ok()?.trim().parse().ok()
}

/// Writes the files, 100 per folder, and returns their total size.
fn fill(root: &Path) -> u64 {
    let mut bytes = 0;
    for n in 0..FILES {
        let folder = n / 100;
        let dir = root.join(format!("in/{}/{folder}", folder % 10));
        if n % 100 == 0 {
            std::fs::create_dir_all(&dir).unwrap();
        }
        let extension = ["pdf", "txt", "dat", "log"][n % 4];
        let content = format!("{n}\n").repeat(1 + n % 700);
        bytes += content.len() as u64;
        std::fs::write(dir.join(format!("f{n}.{extension}")), content).unwrap();
    }
    bytes
}

fn count_files(dir: &Path) -> usize {
    let entries = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap());
    entries
        .map(|e| {
            if e.file_type().unwrap().is_dir() {
                count_files(&e.path())
            } else {
                1
            }
        })
        .sum()
}

/// Runs one phase and records its figures.
fn measure<T>(name: &str, figures: &mut Vec<serde_json::Value>, run: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = run();
    let time = start.elapsed();
    let kib = memory_kib();
    figures.push(serde_json::json!({
        "phase": name,
        "seconds": time.as_secs_f64(),
        "files_per_second": FILES as f64 / time.as_secs_f64(),
        "memory_kib": kib,
    }));
    assert!(time < MAX_TIME, "{name} took {time:?}");
    assert!(kib.is_none_or(|k| k < MAX_KIB), "{name} used {kib:?} KiB");
    result
}

#[test]
fn a_large_tree_is_planned_applied_and_undone() {
    let tree = tempfile::tempdir().unwrap();
    let receipts = tempfile::tempdir().unwrap();
    let file = receipts.path().join("receipt.jsonl");
    let bytes = fill(tree.path());
    let scope = Scope::new([tree.path()]).unwrap();
    let rule = |extension: &str, into: &str| Rule {
        when: Match {
            extensions: vec![extension.into()],
            ..Match::default()
        },
        into: into.into(),
    };
    let job = Job::Organize(Organize {
        sources: vec![tree.path().into()],
        target: tree.path().into(),
        rules: vec![rule("pdf", "Docs"), rule("txt", "Text")],
    });
    let mut figures = Vec::new();

    let planned = measure("plan", &mut figures, || plan(&scope, &job).unwrap());
    let moves = planned
        .ops
        .iter()
        .filter(|op| matches!(op, Op::Move { .. }))
        .count();
    assert_eq!((moves, planned.ops.len()), (MOVED, MOVED + 2));
    assert_eq!(planned.skipped.len(), FILES - MOVED);
    assert!(
        planned
            .skipped
            .iter()
            .all(|s| s.reason == SkipReason::NoRule)
    );

    let receipt = measure("apply", &mut figures, || {
        apply(&scope, &planned, &file).unwrap()
    });
    assert!(receipt.is_complete(), "{:?}", receipt.failure);
    assert_eq!(count_files(&tree.path().join("Docs")), MOVED / 2);
    assert_eq!(count_files(&tree.path().join("Text")), MOVED / 2);
    assert_eq!(count_files(tree.path()), FILES);

    let again = measure("plan again", &mut figures, || plan(&scope, &job).unwrap());
    assert!(again.is_empty());
    let loaded = measure("load", &mut figures, || {
        Receipt::load(&scope, &file).unwrap()
    });
    let report = measure("undo", &mut figures, || undo(&scope, &loaded).unwrap());
    assert!(report.is_complete());
    assert_eq!(report.restored.len(), MOVED);
    assert_eq!(count_files(&tree.path().join("in")), FILES);

    let record = serde_json::json!({
        "files": FILES,
        "bytes": bytes,
        "moved": MOVED,
        "system": std::env::consts::OS,
        "debug_build": cfg!(debug_assertions),
        "phases": figures,
    });
    let text = serde_json::to_string_pretty(&record).unwrap();
    println!("{text}");
    std::fs::write(
        Path::new(env!("CARGO_TARGET_TMPDIR")).join("large-tree.json"),
        text,
    )
    .unwrap();
}
