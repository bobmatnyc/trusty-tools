//! #14646: `console_metrics` answers within its deadline when a step blocks.
//!
//! Why: the console gives up on this call at 30 s, and the daemon had no
//! total bound, so one blocked step held the reply past the console's limit.
//! This file uses only `pub` API that exists at the base commit
//! `0abdf89bc5`, so it builds and runs there: the call does not return and
//! the test fails at its 27 s bound. After the fix it answers at the 20 s
//! production deadline.
//! What: holds every resident palace's drawer lock for writing, which blocks
//! the count step on its first palace, then calls the public handler. The
//! reply must be partial, with every figure that depends on the counts null and
//! every row unavailable. Once the locks are released, a second call must get
//! the slot back and answer in full.
//! Test: this IS the test module.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use trusty_memory::AppState;
use trusty_memory::console_metrics::handle_console_metrics;
use trusty_memory::engine::PalaceRegistry;
use trusty_memory::engine::palace::{Palace, PalaceId};

/// Palaces to seed: more than the report's 20 rows.
const ESTATE: usize = 25;

/// The production deadline is 20 s; past this the reply is late.
const REPLY_BOUND: Duration = Duration::from_secs(27);

/// Why (#14646): a step that blocks must not hold the reply past the console's
/// 30 s limit, and the counts it did not finish must read as unknown.
/// What: see the module docs.
/// Test: this is the test.
#[tokio::test]
async fn a_blocked_count_answers_partial_within_the_deadline() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data_root = tmp.path().to_path_buf();
    // `new()` holds 64 handles, so all 25 palaces stay resident.
    let registry = PalaceRegistry::new();
    let mut handles = Vec::with_capacity(ESTATE);
    for i in 0..ESTATE {
        let id = format!("held-{i:02}");
        let palace = Palace::new(PalaceId::new(id.clone()), id.clone(), data_root.join(&id));
        handles.push(
            registry
                .create_palace(&data_root, palace)
                .unwrap_or_else(|e| panic!("create_palace({id}) failed: {e:#}")),
        );
    }
    let mut state = AppState::new(data_root);
    state.registry = Arc::new(registry);

    // The directory order decides which palace is counted first, so every
    // palace's lock is held.
    let guards: Vec<_> = handles.iter().map(|h| h.drawers.write()).collect();
    let started = Instant::now();
    let reply = tokio::time::timeout(REPLY_BOUND, handle_console_metrics(&state, json!({})))
        .await
        .unwrap_or_else(|_| {
            panic!("no reply within {REPLY_BOUND:?} while a count step was blocked")
        })
        .expect("console_metrics must not return Err");
    let waited = started.elapsed();
    drop(guards);

    let metrics = &reply["metrics"];
    assert_eq!(metrics["partial"], true, "{metrics}");
    assert_eq!(
        metrics["missing_phases"],
        json!(["palace_counts", "row_usage", "store_walk"])
    );
    assert_eq!(metrics["palace_count"], ESTATE, "the listing did finish");
    for field in [
        "counted_palace_count",
        "cached_palace_count",
        "total_drawers",
        "total_vectors",
        "total_rooms",
        "total_kg_triples",
        "disk_bytes",
    ] {
        assert!(
            metrics[field].is_null(),
            "{field} did not finish and must be null, never 0: {}",
            metrics[field]
        );
    }
    let rows = metrics["palaces"].as_array().expect("palaces array");
    assert_eq!(rows.len(), 20);
    for row in rows {
        assert_eq!(row["stats_source"], "unavailable", "{row}");
        assert!(row["drawer_count"].is_null(), "{row}");
        assert!(row["stats_error"].is_string(), "{row}");
    }
    assert!(
        waited >= Duration::from_secs(19),
        "the reply waited for the deadline, not less: {waited:?}"
    );

    // The abandoned work ends at its next palace once the lock is free, which
    // frees the slot; this call waits for it and answers in full.
    let full = tokio::time::timeout(REPLY_BOUND, handle_console_metrics(&state, json!({})))
        .await
        .expect("a second call after the block clears must answer")
        .expect("console_metrics must not return Err");
    let metrics = &full["metrics"];
    assert!(metrics.get("partial").is_none(), "{metrics}");
    assert_eq!(metrics["counted_palace_count"], ESTATE);
    assert_eq!(metrics["total_drawers"], 0);
    assert!(metrics["disk_bytes"].is_u64(), "{metrics}");
}
