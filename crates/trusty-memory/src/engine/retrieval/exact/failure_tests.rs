//! A lookup that failed says so, and the other hits still come (#14232).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::lookup::{
    Budgets, ExactWindow, HolderFacts, Lookup, Replaced, Similarity, common_literals, finish,
    settle,
};
use super::question::Question;
use super::recall::CheckedRecall;
use super::report::{TextSearchReason, TextSearchReport, TextSearchState};
use super::scan::{Holder, MatchedIn, Scan, run_scan, scan_blocking};
use super::support::{Bed, FAR, counts, ids};
use crate::engine::decay::DecayConfig;
use crate::engine::palace::Drawer;
use crate::engine::retrieval::recall_log_tests::Capture;
use crate::engine::retrieval::scope::{RecallScope, RoomGate};
use crate::engine::retrieval::superseded_edges::ResolvedEdges;
use crate::engine::store::embedder_identity::{EmbedderIdentity, IdentityCheck};

fn state(recall: &CheckedRecall) -> (TextSearchState, Vec<TextSearchReason>) {
    let report = recall.text_search.as_ref().expect("a report");
    (report.state, report.reasons.clone())
}

#[tokio::test]
async fn unreadable_rows_make_the_answer_partial() {
    let mut bed = Bed::new("#5290").await;
    bed.handle.drawer_load_degraded = true;
    let got = bed.ask().await;
    assert_eq!(
        state(&got),
        (
            TextSearchState::Partial,
            vec![TextSearchReason::DrawersUnreadable]
        )
    );
    assert_eq!(
        counts(&got).3,
        "No match found, but some memories could not be checked."
    );
}

#[tokio::test]
async fn a_scan_past_its_limit_is_a_failure_and_not_a_zero() {
    let mut bed = Bed::new("#5290").await;
    bed.add("closes #5290", FAR).await;
    let budgets = Budgets {
        scan: Duration::ZERO,
        ..Budgets::default()
    };
    let got = bed.run(&bed.request(), budgets).await;
    assert_eq!(
        state(&got),
        (
            TextSearchState::Failed,
            vec![TextSearchReason::ScanTimedOut]
        )
    );
    assert_eq!(
        counts(&got),
        (
            None,
            0,
            None,
            "The search for exact matches did not finish."
        )
    );
    assert_eq!(ids(&got), ids(&bed.ask_vector_only().await));
}

/// The limits of the design, section 3.1 and 3.2. Tests run with ample ones,
/// so no other test sees a wrong value here.
#[test]
fn the_production_limits_are_those_of_the_design() {
    let limits = Budgets::production();
    assert_eq!(limits.scan, Duration::from_millis(500));
    assert_eq!(limits.supersession, Duration::from_millis(200));
}

/// A held drawer lock cannot hold the scan past its limit.
#[test]
fn a_locked_drawer_table_is_a_timeout() {
    let drawers = parking_lot::RwLock::new(vec![Drawer::new(Uuid::nil(), "#5290")]);
    let literals = Question::parse("#5290").literals;
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = crate::engine::retrieval::tests::make_handle(dir.path());
    let gate = RoomGate::new(None, &handle.kg);
    let _held = drawers.write();
    std::thread::scope(|threads| {
        let scan = threads.spawn(|| {
            let deadline = Instant::now() + Duration::from_millis(20);
            let decay = DecayConfig::default();
            scan_blocking(&gate, &drawers, &decay, &literals, deadline).map(|_| ())
        });
        let got = scan.join().expect("scan thread");
        assert_eq!(got, Err(TextSearchReason::ScanTimedOut));
    });
}

#[test]
fn an_unreadable_scope_is_a_failure_and_not_a_zero() {
    let drawers = parking_lot::RwLock::new(vec![Drawer::new(Uuid::nil(), "#5290")]);
    let literals = Question::parse("#5290").literals;
    let got = scan_blocking(
        &RoomGate::unreadable(),
        &drawers,
        &DecayConfig::default(),
        &literals,
        Instant::now() + Duration::from_secs(5),
    );
    assert_eq!(got.map(|_| ()), Err(TextSearchReason::ScopeUnresolved));
}

/// The vectors are from another model, so neither lane can compare them.
#[tokio::test]
async fn a_failed_similarity_lookup_is_partial_and_keeps_the_match() {
    let mut bed = Bed::new("#5290").await;
    let holder = bed.add("closes #5290", FAR).await;
    bed.handle.vector_store.identity_gate().record(
        IdentityCheck::Mismatch {
            stored: EmbedderIdentity::new("model-a", 384, false),
            active: EmbedderIdentity::new("model-b", 384, false),
        },
        None,
    );
    let got = bed.ask().await;
    assert_eq!(ids(&got)[0], holder);
    assert_eq!(
        state(&got),
        (
            TextSearchState::Partial,
            vec![TextSearchReason::SimilarityLookupFailed]
        )
    );
    assert_eq!(
        counts(&got).3,
        "1 shown of 1 that holds #5290. Some memories could not be checked."
    );
}

/// A drawer without a vector is no failure: it scores with similarity 0.
#[tokio::test]
async fn a_holder_without_a_vector_is_returned_and_the_state_is_ok() {
    let bed = Bed::new("#5290").await;
    let drawer = Drawer::new(Uuid::nil(), "closes #5290");
    let id = drawer.id;
    bed.handle.add_drawer(drawer);
    let got = bed.ask().await;
    assert_eq!(state(&got), (TextSearchState::Ok, vec![]));
    assert_eq!(got.hits[0].result.drawer.id, id);
    assert!((got.hits[0].result.score - 0.45).abs() < 1e-5);
}

/// The lookup cannot finish: its read of the graph store is blocked until the
/// answer is there. The scan reads that store too, so it runs before.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // holding the store lock is the point
async fn a_supersession_lookup_past_its_limit_is_partial() {
    let mut bed = Bed::new("#5290").await;
    let holder = bed.add("closes #5290", FAR).await;
    let budgets = Budgets {
        supersession: Duration::from_millis(1),
        ..Budgets::default()
    };
    let question = Question::parse(&bed.query);
    let scope = RecallScope::All;
    let scan = run_scan(&bed.handle, &scope, &question.literals, budgets.scan).await;
    let lookup = Lookup {
        handle: &bed.handle,
        query: &bed.query,
        literals: None,
        scope: &scope,
        top_k: 10,
        deep: false,
        replaced: Replaced::LeaveOut,
        budgets,
        #[cfg(feature = "server")]
        pooled: None,
    };
    let known = Similarity::Of(Some(&bed.vector));

    let store = bed.handle.kg.store();
    let held = store.hold_reads_for_test();
    let got = finish(&lookup, 2, &question, scan, known, vec![]).await;
    drop(held);

    assert_eq!(got.ranked.len(), 1);
    assert_eq!(got.ranked[0].drawer.id, holder);
    assert_eq!(got.report.state, TextSearchState::Partial);
    assert_eq!(
        got.report.reasons,
        [TextSearchReason::SupersessionLookupTimedOut]
    );
}

/// `settle` over one holder of `#5290`, with the given replacement lookup.
fn settled(replaced: Result<ResolvedEdges, TextSearchReason>) -> ExactWindow {
    let question = Question::parse("#5290");
    let scan = Scan {
        holders: vec![Holder {
            drawer: Drawer::new(Uuid::nil(), "closes #5290"),
            importance: 0.5,
            matched: vec![(0, MatchedIn::Content)],
        }],
        plain: vec![Default::default()],
        live: 1,
        rooms_unread: false,
    };
    let common = common_literals(&question, &scan);
    let facts = HolderFacts {
        similarity: Ok(HashMap::new()),
        replaced,
    };
    let report = TextSearchReport::default();
    let policy = Replaced::LeaveOut;
    settle(policy, 2, &question, scan, &common, facts, vec![], report)
}

#[test]
fn a_failed_supersession_lookup_is_partial_and_keeps_the_match() {
    let failed = Err(TextSearchReason::SupersessionLookupFailed);
    let unread = Ok(ResolvedEdges {
        edges: HashMap::new(),
        unread: true,
    });
    for replaced in [failed, unread] {
        let got = settled(replaced);
        assert_eq!(got.ranked.len(), 1);
        assert_eq!(got.report.state, TextSearchState::Partial);
        assert_eq!(
            got.report.reasons,
            [TextSearchReason::SupersessionLookupFailed]
        );
    }
    let fine = settled(Ok(ResolvedEdges::default()));
    assert_eq!(fine.report.state, TextSearchState::Ok);
}

#[tokio::test]
async fn a_ninth_literal_is_named_and_the_answer_is_partial() {
    let query = "#101 #102 #103 #104 #105 #106 #107 #108 #109";
    let mut bed = Bed::new(query).await;
    let eighth = bed.add("closes #108", FAR).await;
    let ninth = bed.add("closes #109", FAR).await;
    let got = bed.ask().await;
    assert_eq!(ids(&got)[0], eighth);
    assert!(!ids(&got).contains(&ninth));
    let report = got.text_search.as_ref().expect("a report");
    assert_eq!(report.exact.len(), 8);
    assert_eq!(report.skipped, ["#109"]);
    assert_eq!(report.state, TextSearchState::Partial);
    assert_eq!(report.reasons, [TextSearchReason::LiteralSkipped]);
}

/// The frozen functions cannot return a state, so they log one that is bad.
#[tokio::test]
async fn the_older_functions_find_the_holder_and_log_a_bad_state() {
    use crate::engine::retrieval::layers::{
        recall, recall_deep_with_default_embedder, recall_with_default_embedder,
    };

    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let mut bed = Bed::new("#5290").await;
    let holder = bed.add("closes #5290", FAR).await;
    let mut old = Drawer::new(Uuid::nil(), "opens #5290");
    old.mark_retired_by(holder);
    let old = bed.add_drawer(old, 0.9).await;
    let embedder = crate::engine::retrieval::shared_embedder()
        .await
        .expect("embedder");
    for degraded in [false, true] {
        bed.handle.drawer_load_degraded = degraded;
        let handle = &bed.handle;
        let plain = recall_with_default_embedder(handle, "#5290", 10).await;
        let deep = recall_deep_with_default_embedder(handle, "#5290", 10).await;
        for hits in [plain.expect("recall"), deep.expect("deep recall")] {
            assert_eq!(hits[0].drawer.id, holder);
            assert!(hits.iter().all(|r| r.drawer.id != old));
        }
        // The scoped path leaves a replaced drawer to its caller.
        let scoped = recall(handle, embedder.as_ref(), "#5290", 10).await;
        let scoped = scoped.expect("scoped recall");
        assert_eq!(scoped[0].drawer.id, holder);
        assert!(scoped.iter().any(|r| r.drawer.id == old));
        let logged = capture.text().contains("exact matches is incomplete");
        assert_eq!(logged, degraded);
    }
}
