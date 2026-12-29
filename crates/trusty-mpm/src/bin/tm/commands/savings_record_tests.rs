//! Tests for `tm savings record` (#13629).
//!
//! Why: the reader's only path onto the ledger; a retry must write nothing and
//! a refused row must exit non-zero so the reader logs it.
//! What: temp-directory ledgers; the rows are read back as JSON lines.
//! Test: this file.

use super::*;

fn read(read_id: &str, form: &str) -> SavingsRecordKind {
    SavingsRecordKind::Read {
        session_id: "sess-a".to_string(),
        read_id: read_id.to_string(),
        doc_version: "sha256-aaaa".to_string(),
        form: form.to_string(),
        full_tokens: 1_000,
        returned_tokens: 200,
        input_per_million: Some(3.0),
        model_source: String::new(),
        estimated: true,
    }
}

fn build(session_id: &str) -> SavingsRecordKind {
    SavingsRecordKind::Build {
        session_id: session_id.to_string(),
        doc_version: "sha256-aaaa".to_string(),
        input_tokens: 300,
        output_tokens: 100,
        cost_usd: 0.0012,
        model_source: String::new(),
        estimated: false,
    }
}

/// #13629: a caller price, and every build, must never ask for the session's.
fn no_lookup(session_id: &str) -> anyhow::Result<ParentModel> {
    panic!("looked up a price for {session_id} that the row does not need");
}

fn ledger_lines(ledger: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(ledger)
        .expect("read ledger")
        .lines()
        .map(|line| serde_json::from_str(line).expect("json line"))
        .collect()
}

/// A retried read (same `read_id`) is written once.
#[test]
fn record_writes_a_read_once_per_read_id() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = trusty_mpm::core::savings::savings_log_in(dir.path());
    let kind = read("r-1", "summary");
    assert_eq!(
        record(&ledger, &kind, no_lookup).expect("first"),
        AppendOnce::Appended
    );
    assert_eq!(
        record(&ledger, &kind, no_lookup).expect("retry"),
        AppendOnce::AlreadyPresent
    );
    let rows = ledger_lines(&ledger);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["technique"], "summarizer");
    assert_eq!(rows[0]["kind"], "read");
    assert_eq!(rows[0]["read_id"], "r-1");
    assert_eq!(rows[0]["tokens_saved"], 800);
}

/// A second build of one `doc_version`, from another session, is not written.
#[test]
fn record_writes_a_build_once_per_doc_version() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = trusty_mpm::core::savings::savings_log_in(dir.path());
    assert_eq!(
        record(&ledger, &build("sess-a"), no_lookup).expect("first"),
        AppendOnce::Appended
    );
    assert_eq!(
        record(&ledger, &build("sess-b"), no_lookup).expect("second"),
        AppendOnce::AlreadyPresent
    );
    let rows = ledger_lines(&ledger);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["kind"], "build");
    assert_eq!(rows[0]["tokens_saved"], -400);
}

/// An unknown form or a path for an id is an error and writes nothing.
#[test]
fn record_refuses_a_row_it_cannot_write() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = trusty_mpm::core::savings::savings_log_in(dir.path());
    assert!(record(&ledger, &read("r-1", "sideways"), no_lookup).is_err());
    assert!(record(&ledger, &read("/srv/notes.md", "summary"), no_lookup).is_err());
    assert!(!ledger.exists(), "a refused row writes nothing");
}

/// #13629: a failed price lookup, here the unresolved managed root, is an error
/// that keeps its cause and writes nothing.
#[test]
fn record_writes_nothing_when_the_price_lookup_fails() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = trusty_mpm::core::savings::savings_log_in(dir.path());
    let mut kind = read("r-1", "summary");
    if let SavingsRecordKind::Read {
        input_per_million, ..
    } = &mut kind
    {
        *input_per_million = None;
    }
    let err = record(&ledger, &kind, |_| Err(anyhow::anyhow!("no managed root")))
        .expect_err("a read without a price is refused");
    assert!(format!("{err:#}").contains("no managed root"), "{err:#}");
    assert!(!ledger.exists(), "a refused row writes nothing");
}
