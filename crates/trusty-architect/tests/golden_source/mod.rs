//! #12285: the provenance check every W2e golden passes.
//!
//! Why: the parity target is the Architect checkout's scripts at a phase freeze
//! commit, never the in-repo python/ copy (Architect ruling 07:05Z).
//! #12433: the bundled
//! `python/trusty-architect/scripts` is the truth; a golden recorded from it
//! carries a `bundled_source` record at a [`BUNDLED`] commit.

use serde_json::Value;

/// #12285: the phase freeze commits a golden may be recorded from (P1, P2, P3,
/// then the W3c hook baseline); #12302: the W5b server freeze (after the
/// eea72b4702 harness change and the de6a0707f5 Briefs views); #12502: the W3c
/// hook baseline after the 400-character IL line change.
pub const FREEZES: [&str; 12] = [
    "60d8a977506d64d4039c20dd184573f2d0916568",
    "0fbbc81eedbd44359fd8f6b884d6cb018abc7908",
    "2088d57a4b5813d1f21ba4d7ca4a02ddf2dd9fef",
    // #12291: one golden baseline for both W3c hook slices (Architect ruling 10:43Z).
    "703709e56fae6f8aa4459d49559e410c2548d83f",
    "de6a0707f52c236f80bdcddd8d4a92794d5754be",
    // #12502: the W3c hook goldens (golden.json, golden_w3c2.json) after the 241-400 character IL warn rule.
    "57cb71a473231f47a03d972ca6591353691d12b3",
    // #12301: the stable-script port goldens (Architect HEAD on 2026-12-07; later slices reuse it).
    "a0c198320b5f20b01194ef8771a703a51ccd77e0",
    // #12294: the T20 re-sync freeze (Architect HEAD on 2026-12-08; datg, il_remind and later slices).
    "2b2096bf0670bc335aa5e5aa77835d1800997d88",
    // #12298: the W4a re-freeze (dispatch, stamp, hook and fresh goldens; `fresh` fails closed).
    "78fc1e288861491591234216a2dc5647ba689f47",
    // #12294 C4a: the poller-parity freeze (gh_limit.poll, svc_probe.poll, id_headroom.poll, poller drift).
    "052219389e5421e6a8779e16c99b5eae2273d9db",
    // #12294: the datg dash relink and il_dashboard_sync open_item_for freeze (Architect HEAD on 2026-12-15;
    // the ilsync and ilsync_close goldens; hooks/golden_w3c2.json: ilio warn rows and the questions-queue filter).
    "8f07e79e0fab359fdeb73548e8a63be72abfd760",
    // #12087: the runtime_selftest replay freeze (Architect HEAD on 2026-12-19).
    "c825fbee2131e6c1e995c4a51b8d58dcdc7a873b",
];

/// #12433: the trusty-tools commits a golden may record the bundled
/// `python/trusty-architect/scripts` from (the bundled copy is the truth).
#[allow(dead_code)] // #12433: read by `bundled_source_problems` only.
pub const BUNDLED: [&str; 2] = [
    "6ef3c3d5ada7955f6fab54f114d2a09b26fa525d",
    // #12298: the `datg_ready` golden (datg_read.py and datg_store.py changed since the first).
    "30bd7c3ca7b8e81c6be7c7c86585f66e15fd05f8",
];

/// #13516: the Architect commit the answer-replay golden (`fixtures/serve_answer`) is recorded from;
/// the answer rule landed in it (#13515), after the W5b freeze in [`FREEZES`].
#[allow(dead_code)] // #13516: read by `answer_source_problems` only.
pub const ANSWER_FREEZE: [&str; 1] = ["c9f26e526474bd815a6c9763f14bb4eb58c06a96"];

/// Why: the answer-replay golden must name the scripts it came from (#13516).
/// What: [`record_problems`] over `golden["source"]` with [`ANSWER_FREEZE`] as the allowed commit.
/// Test: `the_answer_replay_cases_match_the_python_golden`.
#[allow(dead_code)] // #13516: only `dashboard_answer_once` reads it.
pub fn answer_source_problems(golden: &Value) -> Vec<String> {
    record_problems(&golden["source"], &ANSWER_FREEZE)
}

/// Why: a golden recorded from the bundled copy must name it, as a freeze golden names its freeze (#12433).
/// What: [`record_problems`] over `golden["bundled_source"]`, with [`BUNDLED`] as the allowed commits.
/// Test: `bootstrap_golden_records_its_source`.
#[allow(dead_code)] // #12433: only the bootstrap and session goldens carry a bundled source.
pub fn bundled_source_problems(golden: &Value) -> Vec<String> {
    record_problems(&golden["bundled_source"], &BUNDLED)
}

/// Why: a golden is a parity target only when it names the frozen scripts it came from (#12285).
/// What: the `source` record `fixtures/freeze_source.py` writes: a portable repo label, a freeze
/// commit, the `scripts/` tree id and one blob id per script; returns the problems found.
/// Test: `briefs_golden_records_its_source`, `profiles_golden_records_its_source`.
#[allow(dead_code)] // #12433: session_parity reads only the bundled record.
pub fn source_problems(golden: &Value) -> Vec<String> {
    record_problems(&golden["source"], &FREEZES)
}

/// One source record: a portable repo label, an allowed commit, a tree id and one blob per script.
fn record_problems(s: &Value, commits: &[&str]) -> Vec<String> {
    let hex40 = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let mut bad = Vec::new();
    if !s["repo"]
        .as_str()
        .is_some_and(|r| !r.is_empty() && !r.contains('/'))
    {
        bad.push(format!("repo is not a portable label: {}", s["repo"]));
    }
    if !s["commit"].as_str().is_some_and(|c| commits.contains(&c)) {
        bad.push(format!(
            "commit is not an allowed source commit: {}",
            s["commit"]
        ));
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
