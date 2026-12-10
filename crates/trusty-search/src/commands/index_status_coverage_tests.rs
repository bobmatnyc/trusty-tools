//! #13283: the plain `status <index>` views report semantic coverage from
//! `semantic_coverage.vectors_present`, never from the per-boot delta.
//!
//! Why: after a daemon restart `stages.semantic.embedded` (the same figure as
//! `semantic_coverage.embedded_this_boot`) reads `0` on a fully embedded index,
//! and the plain view printed that as `0/23,589 chunks  (0%)` — the #4787
//! misreading on the one surface #4787 did not change.
//! What: renders synthetic status bodies through the production renderers and
//! asserts on the semantic line.
//! Test: this module.

use super::{render_status_table, status_line_nontty};

/// A status body shaped like the daemon's, with the given semantic figures.
fn body(
    stage_embedded: Option<u64>,
    chunk_count: u64,
    vectors_present: Option<u64>,
    reason: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "root_path": "/repo",
        "chunk_count": chunk_count,
        "stages": {
            "lexical": { "status": "ready" },
            "semantic": { "status": "ready", "embedded": stage_embedded, "total": chunk_count },
            "graph": { "status": "ready" },
        },
        "semantic_coverage": {
            "chunk_count": chunk_count,
            "vectors_present": vectors_present,
            "vectors_unavailable_reason": reason,
            "vector_quant": vectors_present.map(|_| "f32"),
            "embedded_this_boot": stage_embedded,
        },
    })
}

/// The `semantic` line of the plain table for `body`.
fn semantic_line(body: &serde_json::Value) -> String {
    colored::control::set_override(false);
    render_status_table("idx", body)
        .lines()
        .find(|l| l.trim_start().starts_with("semantic"))
        .map(str::to_owned)
        .unwrap_or_default()
}

/// The issue's restarted-daemon case: every chunk has a vector, nothing was
/// embedded since start, so the line reads 100% with the delta labelled.
#[test]
fn render_status_table_reports_coverage_after_a_restart() {
    let line = semantic_line(&body(Some(0), 23_589, Some(23_589), None));
    assert!(line.contains("23,589/23,589 chunks  (100%)"), "{line}");
    assert!(line.contains("(0 embedded since start)"), "{line}");
    assert!(!line.contains("(0%)"), "{line}");
}

/// The `--watch` non-TTY line reads the same cumulative figure.
#[test]
fn status_line_nontty_reports_coverage_after_a_restart() {
    let line = status_line_nontty(
        "12:00:00",
        "idx",
        &body(Some(0), 23_589, Some(23_589), None),
    );
    assert!(line.contains("23,589/23,589 (100%)"), "{line}");
    assert!(line.contains("(0 embedded since start)"), "{line}");
}

/// A partly embedded index: the percentage follows `vectors_present`, and the
/// per-boot count stays beside it under its own label.
#[test]
fn render_status_table_reports_partial_coverage_with_the_boot_delta_labelled() {
    let line = semantic_line(&body(Some(500), 23_589, Some(11_794), None));
    assert!(line.contains("11,794/23,589 chunks  (49%)"), "{line}");
    assert!(line.contains("(500 embedded since start)"), "{line}");
}

/// No vector store to count: no percentage is printed, so the per-boot delta
/// cannot pass for coverage; the reason is shown instead.
#[test]
fn render_status_table_prints_no_coverage_without_a_vector_count() {
    let line = semantic_line(&body(Some(0), 23_589, None, Some("no_vector_store")));
    assert!(!line.contains('%'), "{line}");
    assert!(line.contains("vectors: no_vector_store"), "{line}");
}
