//! #14194: session warming on the Tantivy word index.
//!
//! Why: warming loads an index before anyone asks, and the word index opens on
//! a thread of its own. Together they must not report ready too early, start a
//! second lane, or leave one behind.
//! What: the real warm request over the real park and restore, on an isolated
//! data dir.
//! Test: this file.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::state::SearchAppState;
use super::tests_13216::{hits, mock_state, park, staged_swap_index};
use super::tests_14194::{degraded, lane_of, ready};
use super::tests_components::IsolatedDataDir;
use super::warm_all::{warm_start_report, warm_status_report, WarmStartRequest};
use crate::core::lexical::{hold_rebuilds, LaneState, TANTIVY_IDS};
use crate::core::registry::IndexId;
use crate::service::persistence::PersistedIndex;

/// One Tantivy index, reindexed, its word files written, and parked.
struct Parked {
    data: IsolatedDataDir,
    _root: tempfile::TempDir,
    state: Arc<SearchAppState>,
    entry: PersistedIndex,
}

impl Parked {
    async fn new(name: &str) -> Self {
        let data = IsolatedDataDir::new();
        TANTIVY_IDS.lock().unwrap().push(name.to_string());
        let state = mock_state().await;
        state.warm.session.set_enabled(true);
        state.warm.set_rss_probe(|| Some(1));
        let (root, entry, handle) = staged_swap_index(&state, name).await;
        ready(&state, name).await;
        drop(handle);
        assert!(park(&state, entry.clone()).await, "the first park");
        Self {
            data,
            _root: root,
            state,
            entry,
        }
    }

    fn name(&self) -> &str {
        &self.entry.id
    }

    /// The directory of the word files.
    fn files(&self) -> PathBuf {
        let lexical = self
            .data
            .path()
            .join("indexes")
            .join(self.name())
            .join("lexical");
        let mut dirs = std::fs::read_dir(&lexical).expect("the word files' parent");
        dirs.next().expect("one word index").expect("entry").path()
    }

    fn ask(&self) -> Value {
        let request = WarmStartRequest {
            index_ids: Some(vec![self.name().to_string()]),
            ..Default::default()
        };
        warm_start_report(&self.state, Some(request)).expect("accepted")
    }

    fn row(&self) -> Value {
        warm_status_report(&self.state)["session"]["indexes"][0].clone()
    }

    /// Wait until the warm's row is in `state`; fails after 30 s.
    async fn until(&self, state: &str) -> Value {
        for _ in 0..3_000 {
            let row = self.row();
            if row["state"] == json!(state) {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never became {state}: {}", self.row());
    }

    fn is_resident(&self) -> bool {
        self.state
            .registry
            .get(&IndexId::new(self.name()))
            .is_some()
    }

    /// Why the word index was rebuilt, from the index status.
    async fn rebuild_reason(&self) -> Value {
        ready(&self.state, self.name()).await["lexical_rebuild_reason"].clone()
    }
}

/// Why: the point of the pair. The files are opened, not built again, and they
/// are open when the row says warmed; the same after every park.
/// What: warm, edit, search, park, warm again. Each time the lane is ready at
/// once, nothing was rebuilt, and a warm without edits holds no writer.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_warm_opens_the_word_files_also_after_another_park() {
    let fx = Parked::new("word-warm-open-14194").await;
    let name = fx.name();
    fx.ask();
    fx.until("warmed").await;
    let lane = lane_of(&fx.state, name).await;
    assert_eq!(lane.state(), LaneState::Ready, "warmed means ready");
    assert!(!lane.has_writer(), "a warm holds no writer");
    assert_eq!(fx.rebuild_reason().await, Value::Null);
    assert!(!degraded(&fx.state, name).await);

    let handle = fx.state.registry.get(&IndexId::new(name)).expect("loaded");
    let edit = "fn park_probe_13216() {}\nfn resumed() {}\n";
    std::fs::write(fx.entry.root_path.join("new.rs"), edit).expect("write");
    let written = handle.indexer.read().await.index_file("new.rs", edit).await;
    written.expect("edit");
    drop(handle);
    assert!(park(&fx.state, fx.entry.clone()).await, "the second park");
    assert_eq!(lane.state(), LaneState::Closed, "a park closes the lane");
    assert!(!lane.has_writer());

    fx.ask();
    fx.until("warmed").await;
    let resumed = lane_of(&fx.state, name).await;
    assert_eq!(resumed.state(), LaneState::Ready);
    assert!(!Arc::ptr_eq(&lane, &resumed), "the old lane is not used");
    assert_eq!(lane.state(), LaneState::Closed, "one open lane only");
    assert_eq!(
        fx.rebuild_reason().await,
        Value::Null,
        "opened, not rebuilt"
    );
    assert!(hits(&fx.state, name).await > 1, "the edit is found");
}

/// Why: a rebuild can take minutes; until it ends a search has no word hits.
/// What: the files are gone and the rebuild waits. The row stays `loading`, a
/// second request joins, a search answers and says what it lacks, and all use
/// one lane. Once rebuilt the row is `warmed`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_rebuild_counts_as_loading() {
    let fx = Parked::new("word-warm-rebuild-14194").await;
    let name = fx.name();
    std::fs::remove_dir_all(fx.files()).expect("lose the files");
    let queue = tokio::task::spawn_blocking(hold_rebuilds).await.unwrap();
    fx.ask();
    for _ in 0..3_000 {
        if fx.is_resident() && lane_of(&fx.state, name).await.state() == LaneState::Rebuilding {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let lane = lane_of(&fx.state, name).await;
    assert_eq!(lane.state(), LaneState::Rebuilding);
    assert!(degraded(&fx.state, name).await, "a search does not wait");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fx.row()["state"], json!("loading"), "{}", fx.row());
    assert_eq!(fx.ask()["joined"], json!([name]));

    drop(queue);
    fx.until("warmed").await;
    assert!(Arc::ptr_eq(&lane, &lane_of(&fx.state, name).await));
    assert!(!degraded(&fx.state, name).await);
}

/// Why: a warm that fails at session start must cost the later search nothing.
/// What: (1) the corpus is away: no index and no word file is touched. (2) The
/// word files cannot be written: the row says so. In both cases the cause is
/// removed and the next search has word hits, with no retry pause.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_failed_warm_leaves_no_lane_and_a_search_recovers() {
    let fx = Parked::new("word-warm-failed-14194").await;
    let name = fx.name();
    let redb = fx.entry.root_path.join(".trusty-search/index.redb");
    let away = redb.with_extension("away");
    std::fs::rename(&redb, &away).expect("set aside");
    fx.ask();
    fx.until("failed").await;
    assert!(!fx.is_resident(), "no index, so no lane");
    std::fs::rename(&away, &redb).expect("put back");
    assert!(hits(&fx.state, name).await > 0);
    assert_eq!(
        fx.rebuild_reason().await,
        Value::Null,
        "the files were kept"
    );
    assert!(park(&fx.state, fx.entry.clone()).await);

    let files = fx.files();
    let blocker = PathBuf::from(format!("{}.building", files.display()));
    std::fs::remove_dir_all(&files).expect("lose the files");
    std::fs::write(&blocker, "in the way").expect("block the rebuild");
    fx.ask();
    let row = fx.until("failed").await;
    let why = row["reason"].as_str().unwrap_or_default();
    assert!(why.contains("word index"), "{row}");
    let lane = lane_of(&fx.state, name).await;
    assert!(!lane.has_writer());
    lane.wait_for_writers();

    std::fs::remove_file(&blocker).expect("clear");
    assert!(hits(&fx.state, name).await > 0, "a search answers");
    ready(&fx.state, name).await;
    assert!(Arc::ptr_eq(&lane, &lane_of(&fx.state, name).await));
    assert!(!degraded(&fx.state, name).await);
}
