//! #14194: the word index after a staged reindex that ended in quarantine.
//!
//! Why: the recovery sweep installs the corpus store by a way of its own.
//! What: the real abort against a held live corpus, then the real sweep.
//! Test: this file.

use std::time::Duration;

use super::identity_10738_tests::{begin, resolve, staged_index};
use crate::core::corpus::CorpusStore;
use crate::core::lexical::{LaneState, WordFilter, TANTIVY_IDS};
use crate::service::server::tests_components::IsolatedDataDir;

/// An abort that cannot reopen the live corpus, then a sweep that can: a file
/// changed afterwards is found by its new words and not by its old ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_swap_quarantine_recovery_brings_the_word_index_back() {
    let _data = IsolatedDataDir::new();
    let id = "word-index-quarantine-14194";
    TANTIVY_IDS.lock().unwrap().push(id.to_string());
    let (_dir, handle, state, live) = staged_index(id).await;
    let lane = handle.indexer.read().await.lexical_lane().cloned().unwrap();
    let ready = || async {
        for _ in 0..2_000 {
            if lane.state() == LaneState::Ready {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never ready: {:?}", lane.status());
    };
    let found = |text: &'static str| {
        let answer = lane.search(text, WordFilter::default(), 5, Duration::from_secs(20));
        async { answer.await.map(|a| (a.hits.len(), a.stale)) }
    };
    ready().await;
    assert_eq!(found("alpha_10738").await, Some((1, false)));

    let tmp = begin(&handle, false).await;
    let holder = CorpusStore::open(&live).expect("hold the live corpus");
    let rollback = super::staging::StagingResolution::Rollback {
        reason: "test".into(),
    };
    assert!(!resolve(&handle, &tmp, &rollback, false).await);
    assert!(handle.indexer.read().await.is_write_quarantined());
    drop(holder);
    assert_eq!(
        crate::service::corpus_reopen::reopen_sweep_once(&state).await,
        1
    );

    ready().await;
    let indexer = handle.indexer.read().await;
    indexer
        .index_file("a.rs", "pub fn omega_10738() -> u8 {\n    2\n}\n")
        .await
        .expect("write after the recovery");
    drop(indexer);
    assert_eq!(found("omega_10738").await, Some((1, false)), "new words");
    assert_eq!(found("alpha_10738").await, Some((0, false)), "old words");
}
