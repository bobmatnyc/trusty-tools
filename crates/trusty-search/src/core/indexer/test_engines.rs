//! Test-only: name the word engine of an index, or run one test on both
//! (#14194).
//!
//! Why: `CodeIndexer::new` takes the engine from `TRUSTY_LEXICAL_ENGINE`, so a
//! test that does not name one tests another engine when the variable is set.
//! `add_chunk` alone keeps a chunk out of redb, where the Tantivy index learns
//! of it.
//! What: [`CodeIndexer::with_memory_words`] for tests of the in-memory BM25
//! index; [`on_both`] and [`TestEngine`] for tests of what a search must give
//! on either engine; [`id_in`] for an index id no parallel test has;
//! [`CodeIndexer::close`] for a test that opens the corpus file again. None of
//! it exists outside `cfg(test)`.
//! Test: `both_engines_run_whatever_the_setting_says`,
//! `close_waits_for_a_worker_that_reads_the_corpus`.

use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;

use super::CodeIndexer;
use crate::core::chunker::RawChunk;
use crate::core::corpus::CorpusStore;
use crate::core::lexical::{LexicalLane, WordEngine};

/// An index id of one test's own: `base` and the name of its scratch `dir`.
///
/// Why: the word files of an index lie in a directory named by its id. Two
/// parallel tests with one id share it, and the lane that opens second closes
/// the first (#14194).
/// What: one directory gives one id, so a test that reopens its index gets the
/// same id again.
/// Test: `one_scratch_directory_gives_one_id`.
pub(crate) fn id_in(base: &str, dir: &Path) -> String {
    let name = dir.file_name().expect("a scratch dir has a name");
    format!("{base}-{}", name.to_string_lossy().trim_start_matches('.'))
}

/// A reopen keeps its id; another test's directory gives another one.
#[test]
#[serial_test::parallel]
fn one_scratch_directory_gives_one_id() {
    let (one, two) = (tempfile::tempdir(), tempfile::tempdir());
    let (one, two) = (one.expect("dir"), two.expect("dir"));
    assert_eq!(id_in("x", one.path()), id_in("x", one.path()));
    assert_ne!(id_in("x", one.path()), id_in("x", two.path()));
}

/// Run `body` on the in-memory engine, then on Tantivy, in this process.
///
/// What: names the engine on stdout, so a failure says which one it was.
pub(crate) async fn on_both<F, Fut>(body: F)
where
    F: Fn(TestEngine) -> Fut,
    Fut: Future<Output = ()>,
{
    for engine in [WordEngine::Memory, WordEngine::Tantivy] {
        println!("word engine: {engine:?}");
        body(TestEngine::new(engine)).await;
    }
}

/// One named engine and the scratch directory of the indexes made on it.
/// Keep it until those indexes are dropped.
pub(crate) struct TestEngine {
    pub(crate) engine: WordEngine,
    dir: tempfile::TempDir,
}

impl TestEngine {
    fn new(engine: WordEngine) -> Self {
        let dir = tempfile::tempdir().expect("scratch dir");
        Self { engine, dir }
    }

    /// `idx`, still empty, on this engine and with a saved corpus; ready.
    ///
    /// Why: two parallel tests with one id would share the id's data directory.
    /// What: adds a number to the id. The corpus and the word files lie in the
    /// scratch directory. The swap attaches the corpus without the
    /// index-identity file, which these tests do not need.
    pub(crate) async fn indexer(&self, mut idx: CodeIndexer) -> CodeIndexer {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        idx.index_id = format!("{}-{n}", idx.index_id);
        let dir = self.dir.path().join(n.to_string());
        std::fs::create_dir(&dir).expect("index dir");
        let corpus = CorpusStore::open(&dir.join("index.redb")).expect("open corpus");
        let mut idx = match self.engine {
            WordEngine::Memory => idx.with_memory_words(),
            WordEngine::Tantivy => {
                let lane = LexicalLane::new(idx.index_id.clone(), dir.join("lexical"));
                idx.with_lexical_lane(lane)
            }
        };
        assert!(idx.swap_corpus_store(Arc::new(corpus)).is_none());
        if let Some(lane) = idx.lexical_lane() {
            lane.settled().await.expect("the word index is built");
        }
        idx
    }

    /// `add_chunk`, with the chunk saved first.
    pub(crate) async fn add(&self, idx: &CodeIndexer, chunk: RawChunk) -> anyhow::Result<()> {
        let corpus = idx.corpus_store().expect("an index of `indexer`");
        corpus.upsert_chunks(std::slice::from_ref(&chunk))?;
        idx.add_chunk(chunk).await
    }
}

/// How long a test waits for a word-index worker to let a corpus go.
const RELEASE_WAIT: Duration = Duration::from_secs(60);

/// Wait until no worker of `lane` holds a corpus store its owner has dropped.
///
/// Why: the thread that opens or rebuilds the Tantivy files keeps the store
/// open for one read after the indexer let it go. An open of the same file
/// meanwhile fails with "Database already open" (#14194).
/// What: call it after the drop and before the open. Fails the test after
/// [`RELEASE_WAIT`]. Nothing to wait for with the in-memory engine.
/// Test: `close_waits_for_a_worker_that_reads_the_corpus`.
pub(crate) async fn corpus_let_go(lane: Option<Arc<LexicalLane>>) {
    if let Some(lane) = lane {
        assert!(
            lane.readers_gone(RELEASE_WAIT).await,
            "a word-index worker still holds the dropped corpus store after {RELEASE_WAIT:?}"
        );
    }
}

/// Take the corpus out of a shared indexer and wait until its file is closed.
pub(crate) async fn close_corpus(indexer: &RwLock<CodeIndexer>) {
    let lane = {
        let mut indexer = indexer.write().await;
        drop(indexer.take_corpus_store());
        indexer.lexical_lane().cloned()
    };
    corpus_let_go(lane).await;
}

impl CodeIndexer {
    /// Drop the indexer and wait until its corpus file can be opened again.
    pub(crate) async fn close(self) {
        let lane = self.lexical_lane().cloned();
        drop(self);
        corpus_let_go(lane).await;
    }

    /// Use the in-memory BM25 index whatever `TRUSTY_LEXICAL_ENGINE` says.
    /// Call it before a corpus is attached.
    #[must_use]
    pub(crate) fn with_memory_words(mut self) -> Self {
        assert!(self.corpus.is_none(), "the engine is named too late");
        self.lexical = None;
        self
    }
}

/// Both engines run, each with its own words, in every setting.
#[tokio::test]
#[serial_test::parallel]
async fn both_engines_run_whatever_the_setting_says() {
    let ran = std::sync::Mutex::new(Vec::new());
    let seen = &ran;
    on_both(|on| async move {
        let idx = on
            .indexer(CodeIndexer::new("on-both", "/tmp/on-both"))
            .await;
        idx.index_file("a.rs", "fn authenticate() {}\n")
            .await
            .expect("index");
        assert_eq!(idx.word_engine(), on.engine);
        let in_memory = !idx.bm25.read().await.is_empty();
        assert_eq!(in_memory, on.engine == WordEngine::Memory);
        seen.lock().expect("ran").push(on.engine);
    })
    .await;
    assert_eq!(
        *ran.lock().expect("ran"),
        [WordEngine::Memory, WordEngine::Tantivy]
    );
}

/// Why: a test that dropped its indexer and opened the corpus file at once
/// failed when the word-index worker was inside a read (#14194).
/// What: stops the worker inside its first page, where the drop alone leaves the
/// file open; `close` returns only after the page, and the file opens then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn close_waits_for_a_worker_that_reads_the_corpus() {
    use std::sync::mpsc::channel;

    let dir = tempfile::tempdir().expect("dir");
    let redb = dir.path().join("index.redb");
    let id = id_in("close-waits", dir.path());
    let lane = LexicalLane::new(id.clone(), dir.path().join("lexical"));
    let (reached, is_reached) = channel();
    let (go, wait) = channel::<()>();
    lane.on_page_read(move || {
        let _ = reached.send(());
        let _ = wait.recv();
    });
    let mut idx = CodeIndexer::new(id, "/tmp/close-waits").with_lexical_lane(lane);
    idx.swap_corpus_store(Arc::new(CorpusStore::open(&redb).expect("open")));
    tokio::task::spawn_blocking(move || is_reached.recv_timeout(RELEASE_WAIT))
        .await
        .expect("join")
        .expect("the worker reads a page");

    let mut closing = tokio::spawn(idx.close());
    let early = tokio::time::timeout(Duration::from_millis(200), &mut closing).await;
    assert!(early.is_err(), "closed while the worker reads");
    assert!(CorpusStore::open(&redb).is_err(), "the worker has the file");

    drop(go);
    closing.await.expect("close");
    CorpusStore::open(&redb).expect("the file is free");
}
