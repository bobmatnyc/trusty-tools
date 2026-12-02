//! #12285: the provenance check every W2e golden passes.
//!
//! Why: the parity target is the Architect checkout's scripts at a phase freeze
//! commit, never the in-repo python/ copy (Architect ruling 07:05Z).

use serde_json::Value;

/// #12285: the phase freeze commits a golden may be recorded from (P1, P2, P3,
/// then the W3c hook baseline).
pub const FREEZES: [&str; 4] = [
    "60d8a977506d64d4039c20dd184573f2d0916568",
    "0fbbc81eedbd44359fd8f6b884d6cb018abc7908",
    "2088d57a4b5813d1f21ba4d7ca4a02ddf2dd9fef",
    // #12291: one golden baseline for both W3c hook slices (Architect ruling 10:43Z).
    "703709e56fae6f8aa4459d49559e410c2548d83f",
];

/// Why: a golden is a parity target only when it names the frozen scripts it came from (#12285).
/// What: the `source` record `fixtures/freeze_source.py` writes: a portable repo label, a freeze
/// commit, the `scripts/` tree id and one blob id per script; returns the problems found.
/// Test: `briefs_golden_records_its_source`, `profiles_golden_records_its_source`.
pub fn source_problems(golden: &Value) -> Vec<String> {
    let hex40 = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let s = &golden["source"];
    let mut bad = Vec::new();
    if !s["repo"]
        .as_str()
        .is_some_and(|r| !r.is_empty() && !r.contains('/'))
    {
        bad.push(format!("repo is not a portable label: {}", s["repo"]));
    }
    if !s["commit"].as_str().is_some_and(|c| FREEZES.contains(&c)) {
        bad.push(format!("commit is not a freeze commit: {}", s["commit"]));
    }
    if !hex40(&s["scripts_tree"]) {
        bad.push(format!(
            "scripts_tree is not a tree id: {}",
            s["scripts_tree"]
        ));
    }
    match s["scripts"].as_object() {
        Some(m) if !m.is_empty() => bad.extend(
            m.iter()
                .filter(|(_, blob)| !hex40(blob))
                .map(|(n, blob)| format!("script {n} has no blob id: {blob}")),
        ),
        _ => bad.push("no scripts recorded".to_owned()),
    }
    bad
}
