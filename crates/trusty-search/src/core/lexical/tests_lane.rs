//! Tests of the word index beside a real redb corpus (#14194): every chunk
//! write reaches it, and whatever happens to the files, it ends exactly right.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::index::FlushStage;
use super::lane_open::sibling;
use super::tests::{Rng, IDS};
use super::{LaneState, LexicalLane, WordFilter};
use crate::core::chunker::{ChunkType, RawChunk};
use crate::core::corpus::{CorpusStore, PathRewrite};

const LONG: Duration = Duration::from_secs(60);

fn chunk(id: &str, content: &str) -> RawChunk {
    RawChunk {
        id: id.to_string(),
        file: id.split(':').next().unwrap_or_default().to_string(),
        start_line: 1,
        end_line: 2,
        content: content.to_string(),
        function_name: None,
        language: Some("rust".to_string()),
        chunk_type: ChunkType::Code,
        calls: Vec::new(),
        inherits_from: Vec::new(),
        chunk_depth: 0,
        parent_chunk_id: None,
        child_chunk_ids: Vec::new(),
        nlp_keywords: Vec::new(),
        nlp_code_refs: Vec::new(),
        virtual_terms: Vec::new(),
    }
}

/// A corpus of the sample chunks and the directory of its word index.
struct Home {
    dir: TempDir,
}

impl Home {
    fn new() -> Self {
        let home = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let mut rng = Rng(23);
        let rows: Vec<_> = IDS.iter().map(|id| chunk(id, &rng.text())).collect();
        home.corpus().upsert_chunks(&rows).unwrap();
        home
    }

    fn corpus(&self) -> Arc<CorpusStore> {
        Arc::new(CorpusStore::open(&self.dir.path().join("index.redb")).unwrap())
    }

    fn files(&self) -> PathBuf {
        self.dir.path().join("data").join("lexical")
    }

    /// Open corpus and lane as a starting daemon does, and wait for the lane.
    fn start(&self) -> (Arc<CorpusStore>, Arc<LexicalLane>) {
        let corpus = self.corpus();
        let lane = LexicalLane::new("test", self.files());
        lane.attach(&corpus);
        wait_ready(&lane);
        (corpus, lane)
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + LONG;
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_ready(lane: &LexicalLane) {
    wait_until("the word index is ready", || {
        lane.state() == LaneState::Ready
    });
}

/// Drop every reference, as a killed process does; nothing is flushed.
fn kill(corpus: Arc<CorpusStore>, lane: Arc<LexicalLane>) {
    let path = corpus.path().to_path_buf();
    lane.discard();
    lane.wait_for_writers();
    drop(lane);
    corpus.unbind_lexical();
    wait_until("the corpus is closed", || Arc::strong_count(&corpus) == 1);
    drop(corpus);
    assert!(path.exists());
}

/// The index holds exactly redb's chunks, at redb's change, with their words.
fn check(corpus: &CorpusStore, lane: &LexicalLane, at: &str) {
    let engine = lane.open_engine().expect("open index");
    let rows = corpus.load_all_chunks().unwrap();
    let ids: BTreeSet<String> = rows.iter().map(|c| c.id.clone()).collect();
    assert_eq!(engine.all_ids().unwrap(), ids, "{at}: ids");
    let stamp = corpus.with_change_state(|now| now.stamp).unwrap();
    assert_eq!(engine.stamp(), stamp, "{at}: change number");
    for word in ["alpha", "delta2", "epsilon", "edited"] {
        let holds = |c: &&RawChunk| c.content.split(' ').any(|w| w == word);
        let want: BTreeSet<_> = rows.iter().filter(holds).map(|c| c.id.clone()).collect();
        let got = engine.matching(word, &WordFilter::default()).unwrap();
        assert_eq!(got, want, "{at}: chunks with {word}");
    }
}

fn rebuilt(lane: &LexicalLane) -> Option<String> {
    lane.status().rebuild_reason
}

/// Each store method that changes chunks is followed at once.
#[test]
fn every_chunk_write_reaches_the_word_index() {
    let home = Home::new();
    let (corpus, lane) = home.start();
    check(&corpus, &lane, "built");
    let ids = |r: std::ops::Range<usize>| IDS[r].iter().map(|s| s.to_string()).collect::<Vec<_>>();

    corpus
        .upsert_chunks(&[chunk(IDS[0], "edited one")])
        .unwrap();
    check(&corpus, &lane, "upsert_chunks");
    let batch = [chunk(IDS[1], "edited two"), chunk("n.rs:1:2", "alpha new")];
    corpus.upsert_batch(&batch, &[]).unwrap();
    check(&corpus, &lane, "upsert_batch");
    corpus.delete_chunks(&ids(2..4)).unwrap();
    check(&corpus, &lane, "delete_chunks");
    corpus
        .delete_file_rows(&ids(4..5), "crates/bar/foo/deep/a.rs")
        .unwrap();
    check(&corpus, &lane, "delete_file_rows");
    let old = corpus.load_all_chunks().unwrap();
    let old = old.iter().find(|c| c.id == IDS[6]).unwrap();
    let mut moved = old.clone();
    moved.id = "moved/ok.rs:1:2".to_string();
    moved.file = "moved/ok.rs".to_string();
    let rewrite = PathRewrite {
        old_id: old.id.clone(),
        old_file: old.file.clone(),
        chunk: moved,
    };
    let outcome = corpus.apply_path_rewrites(&[rewrite]).unwrap();
    assert_eq!(outcome.rewritten, 1);
    check(&corpus, &lane, "apply_path_rewrites");
    let gone = corpus.delete_chunk_entity_and_hash_rows(&ids(8..10), &[], &[]);
    assert_eq!(gone.unwrap().len(), 2);
    check(&corpus, &lane, "delete_chunk_entity_and_hash_rows");
    let failed = corpus.delete_file_rows_failing_before_commit(&ids(7..8), "src/foo");
    assert!(failed.is_err());
    check(&corpus, &lane, "an aborted delete");
    assert_eq!(rebuilt(&lane).as_deref(), Some("no index files"));

    corpus.clear_chunks_and_entities().unwrap();
    wait_ready(&lane);
    check(&corpus, &lane, "clear_chunks_and_entities");
}

/// After a clean stop the files are opened, not rebuilt.
#[test]
fn a_flushed_index_is_opened_without_a_rebuild() {
    let home = Home::new();
    let (corpus, lane) = home.start();
    corpus.upsert_chunks(&[chunk(IDS[0], "edited")]).unwrap();
    assert!(lane.has_writer());
    assert!(lane.flush_blocking());
    assert!(!lane.has_writer(), "no writer is left after a flush");
    kill(corpus, lane);
    let (corpus, lane) = home.start();
    assert_eq!(rebuilt(&lane), None);
    check(&corpus, &lane, "reopened");
}

/// A kill before the flush, or while a commit is or is not yet on disk.
#[test]
fn a_kill_ends_right_or_rebuilt() {
    for stage in [
        None,
        Some(FlushStage::BeforeCommit),
        Some(FlushStage::AfterCommit),
    ] {
        let home = Home::new();
        let (corpus, lane) = home.start();
        corpus.upsert_chunks(&[chunk(IDS[0], "edited")]).unwrap();
        corpus.delete_chunks(&[IDS[1].to_string()]).unwrap();
        if let Some(stage) = stage {
            let engine = lane.open_engine().unwrap();
            *engine.on_flush.lock().unwrap() = Some(Box::new(move |at| {
                anyhow::ensure!(at != stage, "killed");
                Ok(())
            }));
            assert!(engine.flush().is_err());
        }
        kill(corpus, lane);
        let (corpus, lane) = home.start();
        let opened = stage == Some(FlushStage::AfterCommit);
        assert_eq!(rebuilt(&lane).is_none(), opened, "{stage:?}");
        check(&corpus, &lane, &format!("after a kill at {stage:?}"));
    }
}

/// The other engine, or an older run, changed redb while the files lay still.
#[test]
fn changes_made_without_the_word_index_force_a_rebuild() {
    let home = Home::new();
    let (corpus, lane) = home.start();
    assert!(lane.flush_blocking() || !lane.has_writer());
    kill(corpus, lane);
    let corpus = home.corpus();
    // Same ids, same count: only the change number can tell.
    corpus.upsert_chunks(&[chunk(IDS[3], "edited")]).unwrap();
    drop(corpus);
    let (corpus, lane) = home.start();
    let reason = rebuilt(&lane).expect("a rebuild");
    assert!(reason.contains("redb is at"), "{reason}");
    check(&corpus, &lane, "rebuilt");
}

/// A name and what it does to a file.
type Damage<'a> = (&'a str, &'a dyn Fn(&Path));

#[test]
fn damaged_or_missing_files_lead_to_a_rebuild() {
    let flip = |p: &Path| {
        let mut bytes = std::fs::read(p).unwrap();
        bytes[0] ^= 1;
        std::fs::write(p, bytes).unwrap();
    };
    let cut = |p: &Path| std::fs::write(p, [0u8; 3]).unwrap();
    let remove = |p: &Path| std::fs::remove_file(p).unwrap();
    let damage: [Damage; 3] = [("flip", &flip), ("cut", &cut), ("remove", &remove)];
    let home = Home::new();
    for (name, damage) in damage {
        for file in ["idx", "fast", "meta.json"] {
            let (corpus, lane) = home.start();
            kill(corpus, lane);
            let mut files = std::fs::read_dir(home.files()).unwrap();
            let path = files
                .find_map(|f| {
                    let path = f.unwrap().path();
                    path.to_string_lossy().ends_with(file).then_some(path)
                })
                .unwrap();
            damage(&path);
            let (corpus, lane) = home.start();
            assert!(rebuilt(&lane).is_some(), "{name} {file}: served");
            check(&corpus, &lane, &format!("{name} {file}"));
            kill(corpus, lane);
        }
    }
    assert!(
        sibling(&home.files(), "damaged").exists(),
        "kept for a look"
    );
}

/// An unusable directory: queries get no answer, never an error; the lane says
/// so, and it recovers by itself when the cause is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_lane_answers_nothing_and_recovers() {
    let home = Home::new();
    let blocked = home.dir.path().join("data");
    std::fs::write(&blocked, "a file where the directory belongs").unwrap();
    let corpus = home.corpus();
    let lane = LexicalLane::new("test", home.files());
    lane.attach(&corpus);
    wait_until("the lane fails", || lane.state() == LaneState::Failed);
    let ask = |ms| {
        lane.search(
            "common",
            WordFilter::default(),
            5,
            Duration::from_millis(ms),
        )
    };
    assert_eq!(ask(10).await, None);
    assert!(lane.status().last_error.is_some());
    // Writes go on, and are found once the lane is back.
    corpus.upsert_chunks(&[chunk(IDS[0], "edited")]).unwrap();
    std::fs::remove_file(&blocked).unwrap();
    lane.skip_retry_pause();
    drop(ask(10).await);
    wait_ready(&lane);
    let answer = ask(10_000).await.unwrap();
    assert_eq!((answer.hits.len(), answer.stale), (5, false));
    check(&corpus, &lane, "recovered");
}

/// Chunks written while the index is opened or rebuilt are in it when it
/// answers, whatever step the worker had reached.
#[test]
fn writes_during_a_rebuild_are_not_lost() {
    let home = Home::new();
    let corpus = home.corpus();
    let lane = LexicalLane::new("test", home.files());
    for round in 0..20 {
        if round % 2 == 0 {
            // A new attach stops the running worker and starts over.
            drop(std::fs::remove_dir_all(home.files()));
            lane.attach(&corpus);
        }
        for i in 0..5 {
            let id = IDS[(round + i) % IDS.len()];
            match (round + i) % 3 {
                0 => corpus.delete_chunks(&[id.to_string()]).unwrap(),
                _ => corpus.upsert_chunks(&[chunk(id, "alpha edited")]).unwrap(),
            }
        }
        if round % 4 == 3 {
            wait_ready(&lane);
            check(&corpus, &lane, &format!("round {round}"));
        }
    }
}

/// An incremental reindex works on a copy: the index follows it, and follows
/// the live corpus again when the reindex is abandoned.
#[test]
fn an_incremental_swap_keeps_the_index_and_an_abort_restores_it() {
    for commit in [true, false] {
        let home = Home::new();
        let (corpus, lane) = home.start();
        let staged_path = home.dir.path().join("index.redb.tmp");
        let staged = Arc::new(CorpusStore::open_fresh(&staged_path).unwrap());
        staged.copy_all_from(&corpus).unwrap();
        lane.attach(&staged);
        staged
            .upsert_chunks(&[chunk(IDS[0], "edited staged")])
            .unwrap();
        check(&staged, &lane, "staged");
        assert_eq!(rebuilt(&lane).as_deref(), Some("no index files"));
        let kept = if commit { &staged } else { &corpus };
        lane.attach(kept);
        wait_ready(&lane);
        check(kept, &lane, if commit { "committed" } else { "aborted" });
        // A late write of the store that lost does not reach the index.
        let lost = if commit { &corpus } else { &staged };
        lost.upsert_chunks(&[chunk("late.rs:1:2", "alpha")])
            .unwrap();
        check(kept, &lane, "after a late write");
    }
}

/// A forced reindex starts empty: old chunks stay findable meanwhile, and are
/// gone when it is committed.
#[test]
fn a_forced_reindex_drops_the_old_chunks_at_the_end() {
    let home = Home::new();
    let (corpus, lane) = home.start();
    let staged_path = home.dir.path().join("index.redb.tmp");
    let staged = Arc::new(CorpusStore::open_fresh(&staged_path).unwrap());
    // A chunk redb once refused and that no file has any more.
    lane.mark_unsaved(["gone.rs:1:2"].into_iter());
    lane.attach(&staged);
    staged.upsert_chunks(&[chunk(IDS[0], "edited")]).unwrap();
    assert!(lane.may_be_stale(), "the old words still answer");
    staged
        .upsert_chunks(&[chunk("new.rs:1:2", "alpha")])
        .unwrap();
    let engine = lane.open_engine().expect("the index stays open");
    assert_eq!(engine.live(), IDS.len() as u64 + 1, "old and new chunks");
    assert!(!engine.complete());
    lane.attach(&staged);
    wait_until("the reindex is finished", || engine.complete());
    check(&staged, &lane, "finished");
    assert!(!lane.may_be_stale(), "the reindex wrote every chunk");
    assert_eq!(rebuilt(&lane).as_deref(), Some("no index files"));
    drop(corpus);
}

/// A discarded lane has no index, and nothing brings one back.
#[test]
fn a_discarded_lane_stays_closed_and_writes_no_files() {
    let home = Home::new();
    let (corpus, lane) = home.start();
    lane.discard();
    lane.wait_for_writers();
    std::fs::remove_dir_all(home.dir.path().join("data")).unwrap();
    corpus.upsert_chunks(&[chunk(IDS[0], "edited")]).unwrap();
    lane.flush_soon();
    assert!(!lane.flush_blocking());
    assert_eq!(lane.state(), LaneState::Closed);
    assert!(!home.files().exists());
}

/// An idle index writes its changes out without waiting for the timer, and
/// then holds no writer and no thread.
#[test]
fn an_idle_index_is_flushed_soon() {
    let home = Home::new();
    let (corpus, lane) = home.start();
    corpus.upsert_chunks(&[chunk(IDS[0], "edited")]).unwrap();
    assert_eq!(lane.status().pending, 1);
    lane.flush_soon();
    wait_until("the flush", || {
        lane.status().pending == 0 && !lane.lock().flusher_running
    });
    assert!(!lane.has_writer());
    check(&corpus, &lane, "flushed");
}

/// H1: a stop writes every resident row again. Rows that are the same change
/// no number and leave nothing to write.
#[test]
fn writing_the_same_rows_again_changes_nothing() {
    let home = Home::new();
    let (corpus, lane) = home.start();
    let number = |c: &CorpusStore| c.with_change_state(|now| now.stamp).unwrap();
    let before = number(&corpus);
    let mut rows = corpus.load_all_chunks().unwrap();
    corpus.upsert_batch(&rows, &[]).unwrap();
    corpus.upsert_chunks(&rows).unwrap();
    assert_eq!(number(&corpus), before);
    assert_eq!(lane.status().pending, 0);
    rows[3].content = "edited".to_string();
    corpus.upsert_batch(&rows, &[]).unwrap();
    assert_ne!(number(&corpus), before);
    assert_eq!(lane.status().pending, 1, "only the edited row is written");
    check(&corpus, &lane, "one edit in a full sweep");
}

/// M1: a relocated index has two lanes for a while. The new one takes the
/// directory; the old one stops, and never writes there again.
#[test]
fn a_new_lane_on_the_same_files_stops_the_old_one() {
    let home = Home::new();
    let (old_corpus, old) = home.start();
    old_corpus
        .upsert_chunks(&[chunk("old.rs:1:2", "edited")])
        .unwrap();
    let other = Home::new();
    let corpus = other.corpus();
    corpus.delete_chunks(&[IDS[5].to_string()]).unwrap();
    let new = LexicalLane::new("test", home.files());
    new.attach(&corpus);
    assert!(
        old.open_engine().is_none(),
        "the old lane is closed at once"
    );
    wait_ready(&new);
    assert!(!old.flush_blocking());
    old_corpus
        .upsert_chunks(&[chunk("old.rs:1:2", "edited more")])
        .unwrap();
    assert!(
        old.open_engine().is_none(),
        "a write does not open it again"
    );
    assert!(new.flush_blocking());
    check(&corpus, &new, "the new lane");
    kill(corpus, new);
    // The new index was given up: the old lane may serve again.
    old_corpus
        .upsert_chunks(&[chunk("old.rs:1:2", "edited last")])
        .unwrap();
    wait_ready(&old);
    check(&old_corpus, &old, "the old lane again");
}

/// M3: the flush thread must outlive a flush that another thread runs and
/// that fails, or nobody writes the changes and closes the writer.
#[test]
fn a_failed_flush_on_another_thread_is_tried_again() {
    let home = Home::new();
    let (corpus, lane) = home.start();
    let engine = lane.open_engine().unwrap();
    let (reached, held) = std::sync::mpsc::channel();
    *engine.on_flush.lock().unwrap() = Some(Box::new(move |_| {
        reached.send(())?;
        // Long enough for several looks of the flush thread.
        std::thread::sleep(Duration::from_millis(1_000));
        anyhow::bail!("disk full")
    }));
    corpus.upsert_chunks(&[chunk(IDS[0], "edited")]).unwrap();
    std::thread::scope(|scope| {
        let flush = scope.spawn(|| lane.flush_blocking());
        held.recv_timeout(LONG).unwrap();
        assert!(!flush.join().unwrap(), "the flush failed");
    });
    *engine.on_flush.lock().unwrap() = None;
    assert!(lane.has_writer());
    lane.flush_soon();
    wait_until("the changes are written", || !lane.has_writer());
    check(&corpus, &lane, "written later");
}

/// M4: a panic in a flush, or in a save, ends in a rebuild with every change.
#[test]
fn a_panic_in_a_flush_loses_no_change() {
    let home = Home::new();
    let (corpus, lane) = home.start();
    corpus.upsert_chunks(&[chunk(IDS[0], "edited")]).unwrap();
    let engine = lane.open_engine().unwrap();
    *engine.on_flush.lock().unwrap() = Some(Box::new(|_| panic!("a test panic")));
    let flushed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lane.flush_blocking()));
    assert!(!flushed.unwrap_or(false));
    corpus.upsert_chunks(&[chunk(IDS[1], "edited")]).unwrap();
    wait_ready(&lane);
    lane.flush_blocking();
    check(&corpus, &lane, "after the panic");
    kill(corpus, lane);
    let (corpus, lane) = home.start();
    check(&corpus, &lane, "after a restart");
}

/// M5: while redb lacks the newest text of a chunk, answers say so and the
/// exact lane scans; the next good write of that chunk, or its removal, ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn words_redb_refused_mark_every_answer() {
    let home = Home::new();
    let (corpus, lane) = home.start();
    let same = corpus.load_all_chunks().unwrap();
    let same = same.iter().find(|c| c.id == IDS[0]).unwrap().clone();
    let stale = || async {
        let filter = WordFilter::default();
        let words = lane.search("common", filter, 5, LONG).await.unwrap().stale;
        let all = lane.containing_all("common", LONG).await;
        assert_eq!(all.is_none(), words, "both answers agree");
        words
    };
    assert!(!stale().await);
    lane.mark_unsaved([IDS[0], IDS[1]].into_iter());
    assert!(stale().await);
    corpus.upsert_chunks(&[chunk(IDS[2], "edited")]).unwrap();
    assert!(stale().await, "another chunk's write does not help");
    corpus.upsert_chunks(&[same]).unwrap();
    assert!(stale().await, "one of two is saved");
    corpus.delete_chunks(&[IDS[1].to_string()]).unwrap();
    assert!(!stale().await);
}

/// M6: a rebuild that waits for another index's rebuild holds up nobody who
/// wants to close this one.
#[test]
fn a_queued_rebuild_does_not_hold_the_directory() {
    let home = Home::new();
    let corpus = home.corpus();
    let queue = super::hold_rebuilds();
    let lane = LexicalLane::new("test", home.files());
    lane.attach(&corpus);
    wait_until("the rebuild is queued", || {
        lane.state() == LaneState::Rebuilding
    });
    let closer = {
        let lane = Arc::clone(&lane);
        std::thread::spawn(move || {
            lane.discard();
            lane.wait_for_writers();
        })
    };
    wait_until("the lane is closed", || closer.is_finished());
    drop(queue);
}
