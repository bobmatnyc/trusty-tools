//! A warm-boot volume-probe stall parks the index cold instead of dropping it
//! (#12365).
//!
//! Why: a stalled probe used to `continue` past the entry, so it reached
//! neither the registry nor the cold store. Every request then answered
//! index-not-found until the daemon restarted, because the lazy-load path only
//! loads cold-parked entries.
//! What: a real `restore_indexes` over one live legacy entry whose probe is
//! hung by `StallProbe`, with a 1 s probe deadline.
//! Test: `probe_stalled_entry_is_parked_cold_not_dropped`.

use std::path::Path;
use std::sync::Arc;

use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::persistence::PersistedIndex;
use crate::service::warm_boot::stall_probe::StallProbe;
use crate::service::SearchAppState;
use trusty_common::embedder::MockEmbedder;

/// An allowlist under `dir` approving `roots` (#767).
fn approving(dir: &Path, roots: &[&Path]) -> crate::allowlist::AllowlistPaths {
    let paths = crate::allowlist::AllowlistPaths::default()
        .with_allowlist(dir.join("allowlist.toml"))
        .with_project_paths(dir.join("no-projects.json"));
    let cfg = crate::allowlist::AllowlistConfig {
        entries: roots
            .iter()
            .map(|p| crate::allowlist::AllowlistEntry {
                path: p.to_path_buf(),
                name: None,
                exclude: Vec::new(),
                extensions: Vec::new(),
                skip_kg: false,
            })
            .collect(),
    };
    cfg.save_to(&paths.allowlist_file()).expect("allowlist");
    paths
}

/// Why (#12365): the entry skipped by a stalled probe must stay reachable by
/// the lazy-load path. Against af37f62e81 the cold-store assertion fails: the
/// skip dropped the entry outright.
/// What: hangs the probe for the entry's root, boots, and asserts the entry is
/// not loaded (the skip happened), is parked cold, and is counted on the
/// warm-boot summary as a probe skip.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn probe_stalled_entry_is_parked_cold_not_dropped() {
    let data = tempfile::tempdir().expect("data dir");
    let work = tempfile::tempdir().expect("work dir");
    // SAFETY: `#[serial]` with every other env mutator.
    unsafe {
        std::env::set_var("TRUSTY_DATA_DIR", data.path());
        std::env::set_var("TRUSTY_DISABLE_WATCHER", "1");
        std::env::set_var(crate::service::lazy_loader::WARMBOOT_MAX_AGE_HOURS_ENV, "0");
        std::env::set_var("TRUSTY_WARMBOOT_VOLUME_PROBE_SECS", "1");
    }
    let root = work.path().join("stalled-root");
    std::fs::create_dir_all(&root).expect("root");
    let id = "stalled-12365";
    crate::service::persistence::save_index_registry(&[PersistedIndex::new(
        id.to_string(),
        root.clone(),
    )])
    .expect("seed indexes.toml");

    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(16));
    let state = SearchAppState::new(IndexRegistry::new())
        .with_allowlist_paths(approving(data.path(), &[&root]));

    let stall = StallProbe::stalling(&root);
    super::restore::restore_indexes(&state, &embedder, true).await;
    drop(stall);

    let index_id = IndexId::new(id.to_string());
    let skipped_tcc = state
        .warmboot_summary
        .lock()
        .map(|s| s.indexes_skipped_tcc)
        .unwrap_or_default();
    // SAFETY: as above.
    unsafe {
        std::env::remove_var("TRUSTY_WARMBOOT_VOLUME_PROBE_SECS");
        std::env::remove_var(crate::service::lazy_loader::WARMBOOT_MAX_AGE_HOURS_ENV);
    }

    assert!(
        state.registry.get(&index_id).is_none(),
        "the stalled probe must have skipped the eager restore"
    );
    assert_eq!(skipped_tcc, 1, "the skip must be counted as a probe skip");
    assert!(
        state.cold_store.contains(&index_id),
        "#12365: a probe-skipped index must be parked cold so a later request can \
         load it; it was dropped, so it answers index-not-found until a restart"
    );
}

/// Why (#12365 round 2): a colocated-only index — a `.trusty-search/` under a
/// `roots.toml` root with no `indexes.toml` row, the shape
/// `warm_boot_registers_one_corpus_under_exactly_one_id` boots — on a stalled
/// volume was partitioned out before the discovery scan, so it was neither
/// counted nor ever scanned again.
/// What: hangs the probe for a tracked root holding one colocated index,
/// boots with discovery on, and asserts the root is counted as a probe skip.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn stalled_colocated_root_is_counted_then_rescanned() {
    let data = tempfile::tempdir().expect("data dir");
    let work = tempfile::tempdir().expect("work dir");
    // SAFETY: `#[serial]` with every other env mutator.
    unsafe {
        std::env::set_var("TRUSTY_DATA_DIR", data.path());
        std::env::set_var("TRUSTY_DISABLE_WATCHER", "1");
        std::env::set_var(crate::service::lazy_loader::WARMBOOT_MAX_AGE_HOURS_ENV, "0");
        std::env::set_var("TRUSTY_WARMBOOT_VOLUME_PROBE_SECS", "1");
    }
    let root = work.path().join("colocated-only");
    let dir = root.join(crate::service::colocated_storage::COLOCATED_DIR_NAME);
    std::fs::create_dir_all(&dir).expect("colocated dir");
    std::fs::write(dir.join("index.redb"), b"not-a-redb").expect("redb");
    crate::service::roots_registry::upsert_root(root.clone()).expect("track root");
    crate::service::persistence::save_index_registry(&[]).expect("empty indexes.toml");

    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(16));
    let state = Arc::new(
        SearchAppState::new(IndexRegistry::new())
            .with_allowlist_paths(approving(data.path(), &[&root])),
    );

    let stall = StallProbe::stalling(&root);
    super::restore::restore_indexes(&state, &embedder, false).await;
    let skipped_tcc = state
        .warmboot_summary
        .lock()
        .map(|s| s.indexes_skipped_tcc)
        .unwrap_or_default();
    drop(stall);
    // SAFETY: as above.
    unsafe {
        std::env::remove_var("TRUSTY_WARMBOOT_VOLUME_PROBE_SECS");
        std::env::remove_var(crate::service::lazy_loader::WARMBOOT_MAX_AGE_HOURS_ENV);
    }

    assert!(
        state.registry.list().is_empty(),
        "the stalled root was not scanned"
    );
    assert_eq!(
        skipped_tcc, 1,
        "#12365: a colocated root skipped by a probe stall must count as skipped"
    );
    assert_eq!(state.cold_store.probe_skipped_len(), 1, "the root is held");

    // The volume answers again: one recovery pass rescans the root and parks
    // its index cold, where a request's lazy load finds it.
    let cleared = crate::service::skipped_root_recovery::recover_skipped_roots(&state).await;
    assert_eq!(cleared, 1, "the answering root is rescanned");
    assert_eq!(state.cold_store.probe_skipped_len(), 0, "no longer skipped");
    let parked: Vec<_> = state
        .cold_store
        .snapshot()
        .into_iter()
        .filter(|e| e.colocated && e.root_path.ends_with("colocated-only"))
        .collect();
    assert_eq!(
        parked.len(),
        1,
        "the colocated index is parked cold: {parked:?}"
    );
}
