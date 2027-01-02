//! #14194: the word index and the corpus file around a staged reindex.
//!
//! Why: the recovery sweep installs the corpus store by a way of its own, and
//! a word-index worker can outlast the owner of the store it reads.
//! What: the real abort against a held live corpus, then the real sweep; a
//! worker stopped inside a page while the corpus file is opened again.
//! Test: this file.

use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Duration;

use super::identity_10738_tests::{begin, resolve, staged_index};
use crate::core::corpus::{CorpusOpenFailure, CorpusStore};
use crate::core::indexer::CodeIndexer;
use crate::core::lexical::{LaneState, LexicalLane, WordFilter, TANTIVY_IDS};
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
    assert_eq!(found("alpha").await, Some((1, false)));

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
    assert_eq!(found("omega").await, Some((1, false)), "new words");
    assert_eq!(found("alpha").await, Some((0, false)), "old words");
}

/// Start a rebuild and stop it inside its first page, where it holds the corpus
/// store. It goes on when the returned sender is dropped.
async fn stopped_in_a_page(lane: &Arc<LexicalLane>) -> Sender<()> {
    lane.settled().await.expect("the word files are built");
    let (reached, is_reached) = channel();
    let (go, wait) = channel::<()>();
    lane.on_page_read(move || {
        let _ = reached.send(());
        let _ = wait.recv();
    });
    lane.rebuild_now();
    tokio::task::spawn_blocking(move || is_reached.recv_timeout(Duration::from_secs(20)))
        .await
        .expect("join")
        .expect("the rebuild reads a page");
    go
}

/// Why: whoever drops the indexer's store and opens the file at once gets
/// "Database already open" while a worker still reads a page.
/// What: the open is refused as contention during the page and works after
/// `word_readers_gone`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_worker_can_hold_the_corpus_after_its_owner_dropped_it() {
    let _data = IsolatedDataDir::new();
    let id = "word-index-outlasts-14194";
    TANTIVY_IDS.lock().unwrap().push(id.to_string());
    let (_dir, handle, _state, live) = staged_index(id).await;
    let lane = handle.indexer.read().await.lexical_lane().cloned().unwrap();
    let go = stopped_in_a_page(&lane).await;

    drop(handle.indexer.write().await.take_corpus_store());
    let refused = match CorpusStore::open(&live) {
        Ok(_) => panic!("the worker holds the file"),
        Err(e) => CorpusOpenFailure::classify(&e),
    };
    assert_eq!(refused, CorpusOpenFailure::Contention);

    drop(go);
    CodeIndexer::word_readers_gone(Some(lane), Duration::from_secs(20)).await;
    CorpusStore::open(&live).expect("the worker let the file go");
}

/// Why: an abort opens the live corpus again; without its wait for the worker
/// a rebuild that began before the reindex would put the index in quarantine.
/// What: the worker holds the live corpus when the abort starts and lets it go
/// a second later. The abort installs the live corpus.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn an_abort_waits_for_a_worker_that_reads_the_live_corpus() {
    let _data = IsolatedDataDir::new();
    let id = "word-index-abort-14194";
    TANTIVY_IDS.lock().unwrap().push(id.to_string());
    let (_dir, handle, _state, live) = staged_index(id).await;
    let lane = handle.indexer.read().await.lexical_lane().cloned().unwrap();
    let go = stopped_in_a_page(&lane).await;

    let tmp = begin(&handle, false).await;
    assert!(CorpusStore::open(&live).is_err(), "the worker holds it");
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        drop(go);
    });
    let rollback = super::staging::StagingResolution::Rollback {
        reason: "test".into(),
    };
    assert!(!resolve(&handle, &tmp, &rollback, false).await);
    release.await.expect("join");
    let indexer = handle.indexer.read().await;
    assert!(!indexer.is_write_quarantined());
    let store = indexer.corpus_store().expect("the live corpus is back");
    assert_eq!(store.path(), live.as_path());
}
