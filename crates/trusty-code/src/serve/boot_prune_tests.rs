//! #12518 S2b: the background boot prune.
//!
//! Why: boot must not wait on trusty-memory, so the durable lookup and the
//! prune run after the server is up, racing new links (option (b) on
//! PR #12530; deferred finding 6 for the oversize listing).
//! What: drives `prune_after_boot` against the stateful fake
//! (`session::durable_fake`) or a socket nothing serves, over a real
//! workstream store in a tempdir.
//! Test: this file IS the test.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use super::prune_after_boot;
use crate::binding::ProjectBinding;
use crate::session::durable::DurableStore;
use crate::session::durable_fake::{FakeMemory, FakeState, spawn_fake_memory};
use crate::session::registry::SessionRegistry;
use crate::workstreams::{SharedWorkstreamStore, WorkstreamId, WorkstreamStore};

const STALE: &str = "5a4b3c2d-1e0f-4a9b-8c7d-6e5f4a3b2c1d";

struct Rig {
    _dir: tempfile::TempDir,
    project: tempfile::TempDir,
    store: SharedWorkstreamStore,
    ws: WorkstreamId,
    sessions: Arc<SessionRegistry>,
}

/// A workstream store whose one workstream links `STALE`: a session id that
/// is neither live nor durable, so a completed prune drops it.
async fn rig() -> Rig {
    let dir = tempfile::tempdir().expect("data dir");
    let mut store = WorkstreamStore::load(dir.path().join("workstreams.json"))
        .await
        .expect("load");
    let ws = store.create("A").await.expect("create");
    store.bind_session(ws, STALE).await.expect("bind");
    Rig {
        _dir: dir,
        project: tempfile::tempdir().expect("project"),
        store: Arc::new(Mutex::new(store)),
        ws,
        sessions: Arc::new(SessionRegistry::new()),
    }
}

impl Rig {
    fn binding(&self) -> ProjectBinding {
        ProjectBinding::resolve(Some(self.project.path().to_path_buf())).expect("binds")
    }

    async fn linked(&self) -> Vec<String> {
        self.store
            .lock()
            .await
            .get(self.ws)
            .await
            .expect("get")
            .session_ids
    }

    async fn prune(&self, durable: Arc<DurableStore>) {
        let linked: HashSet<String> = self.linked().await.into_iter().collect();
        tokio::time::timeout(
            Duration::from_secs(10),
            prune_after_boot(
                durable,
                self.binding(),
                Arc::clone(&self.sessions),
                Arc::clone(&self.store),
                linked,
            ),
        )
        .await
        .expect("the boot prune must finish");
    }
}

fn fake() -> FakeState {
    Arc::new(std::sync::Mutex::new(FakeMemory::default()))
}

/// #12518 S2b: a session minted and linked while the boot lookup is in flight
/// keeps its link; the stale id the boot pass saw is still pruned. Fails
/// before S2b: the live set is read before the lookup, so the new link goes.
/// Test: this test.
#[tokio::test]
async fn a_link_added_during_the_boot_lookup_is_not_pruned() {
    let state = fake();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    state.lock().unwrap_or_else(|e| e.into_inner()).list_gate = Some(Arc::clone(&gate));
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let rig = Arc::new(rig().await);
    let durable = Arc::new(DurableStore::new(memory.socket().to_path_buf()));

    let pruning = {
        let rig = Arc::clone(&rig);
        tokio::spawn(async move { rig.prune(durable).await })
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .calls
        .iter()
        .any(|c| c == "memory_list")
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "lookup never started"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // A client mints and links a session while memory is still answering.
    let fresh = rig
        .sessions
        .create_with_delegation("new".to_string(), None, rig.binding(), true)
        .id;
    rig.store
        .lock()
        .await
        .bind_session(rig.ws, &fresh)
        .await
        .expect("bind");
    gate.add_permits(10);
    pruning.await.expect("join");

    assert_eq!(rig.linked().await, vec![fresh], "stale pruned, new kept");
}

/// #12518 S2b: memory unreachable during the boot lookup prunes nothing
/// (fail closed). Preserved behaviour: passes before S2b too.
/// Test: this test.
#[tokio::test]
async fn the_boot_prune_prunes_nothing_when_memory_fails() {
    let rig = rig().await;
    let dead = tempfile::tempdir().expect("dead socket dir");
    let durable = Arc::new(DurableStore::new(dead.path().join("memory.sock")));
    rig.prune(durable).await;
    assert_eq!(rig.linked().await, vec![STALE.to_string()]);
}

/// #12518 S2b (deferred finding 6): a boot listing past the memory client's
/// frame cap fails safe: the lookup errors and nothing is pruned. Preserved
/// behaviour: passes before S2b too.
/// Test: this test.
#[tokio::test]
async fn an_oversize_boot_listing_prunes_nothing() {
    let state = fake();
    state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .oversize_list = true;
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let rig = rig().await;
    let durable = Arc::new(DurableStore::new(memory.socket().to_path_buf()));
    assert!(
        durable.durable_session_ids(&rig.binding()).await.is_err(),
        "an oversize listing is not an answer"
    );
    rig.prune(durable).await;
    assert_eq!(rig.linked().await, vec![STALE.to_string()]);
}
