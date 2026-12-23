//! Unit coverage for the archive-ledger reader (#12739).

use super::*;

fn file_with(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write fixture");
    path
}

#[test]
fn missing_ledger_is_unavailable() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::load(&tmp.path().join(ARCHIVE_LEDGER_FILENAME));
    let f = file_with(tmp.path(), "a.jsonl", "x\n");
    assert!(matches!(ledger, Ledger::Unavailable(_)));
    assert!(matches!(
        ledger.confirm("a.jsonl", &f),
        Err(Refusal::NoLedger(_))
    ));
}

#[test]
fn confirm_requires_a_matching_sha() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let f = file_with(tmp.path(), "a.jsonl", "x\n");
    let sha = sha256_file(&f).expect("hash");
    let ledger_path = tmp.path().join(ARCHIVE_LEDGER_FILENAME);
    std::fs::write(
        &ledger_path,
        format!("{{\"file\":\"a.jsonl\",\"sha256\":\"{sha}\",\"key\":\"k\"}}\n"),
    )
    .expect("write ledger");
    let ledger = Ledger::load(&ledger_path);
    assert_eq!(ledger.confirm("a.jsonl", &f), Ok(()));
    assert_eq!(ledger.confirm("b.jsonl", &f), Err(Refusal::NoLine));

    // The same name with other bytes on disk no longer matches.
    std::fs::write(&f, "y\n").expect("rewrite");
    assert_eq!(ledger.confirm("a.jsonl", &f), Err(Refusal::ShaMismatch));
}

#[test]
fn malformed_lines_confirm_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let f = file_with(tmp.path(), "a.jsonl", "x\n");
    let sha = sha256_file(&f).expect("hash");
    let ledger_path = tmp.path().join(ARCHIVE_LEDGER_FILENAME);
    // A truncated line, a line missing `sha256`, and one with a non-string sha.
    std::fs::write(
        &ledger_path,
        format!(
            "{{\"file\":\"a.jsonl\",\"sha256\":\"{sha}\n\
             {{\"file\":\"a.jsonl\"}}\n\
             {{\"file\":\"a.jsonl\",\"sha256\":7}}\n"
        ),
    )
    .expect("write ledger");
    let ledger = Ledger::load(&ledger_path);
    assert_eq!(ledger.malformed(), 3);
    assert_eq!(ledger.confirm("a.jsonl", &f), Err(Refusal::NoLine));
}
