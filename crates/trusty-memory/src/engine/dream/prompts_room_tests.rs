//! #9389: the dream passes never read a drawer in the write-only `prompts` room.
//!
//! Why: a consolidation or a dedup merge folds a drawer's text into another
//! drawer that recall serves, and the fading list returns a preview of it, so
//! each would put a stored prompt back in front of an agent.
//! What: one test per pass — on-demand scoped consolidation (`palace_dream`,
//! `dream_consolidate_room`), the idle semantic pass, dedup, and the fading
//! list. Each seeds `prompts` drawers through `PalaceHandle::remember`, which
//! registers the room the way production writes do.
//! Test: this IS the test module.

use super::*;
use crate::engine::palace::{Palace, PalaceId, RoomType};
use crate::engine::retrieval::{PalaceHandle, seed_shared_embedder_with_mock};
use crate::engine::semantic_consolidation::{
    ConsolidationAction, MockInference, SemanticConsolidationConfig, SemanticConsolidator,
};
use chrono::{Duration as ChronoDuration, Utc};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn prompts() -> RoomType {
    RoomType::Custom("prompts".into())
}

async fn open_handle(name: &str, dir: &tempfile::TempDir) -> Arc<PalaceHandle> {
    seed_shared_embedder_with_mock();
    let palace = Palace {
        id: PalaceId::new(name),
        name: name.into(),
        description: None,
        created_at: Utc::now(),
        data_dir: dir.path().join(name),
    };
    std::fs::create_dir_all(&palace.data_dir).expect("palace dir");
    PalaceHandle::open(&palace).expect("open palace")
}

async fn remember(handle: &Arc<PalaceHandle>, text: &str, room: RoomType, importance: f32) {
    handle
        .remember(text.into(), room, vec![], importance)
        .await
        .expect("remember");
}

fn age_all(handle: &Arc<PalaceHandle>, days: i64) {
    for d in handle.drawers.write().iter_mut() {
        d.created_at = Utc::now() - ChronoDuration::days(days);
    }
}

/// A mock consolidator that would merge every drawer it is shown.
fn merging_consolidator() -> (Arc<SemanticConsolidator>, Arc<AtomicUsize>) {
    let mock = Arc::new(MockInference::new(vec![ConsolidationAction::Merge {
        canonical_content: "a summary built from stored prompts".into(),
        superseded_ids: vec![],
    }]));
    let calls = mock.call_count.clone();
    let cfg = SemanticConsolidationConfig {
        enabled: true,
        ..Default::default()
    };
    (Arc::new(SemanticConsolidator::new(mock, cfg)), calls)
}

/// `palace_dream` / `dream_consolidate_room`: neither the whole palace nor an
/// explicit `room: "prompts"` hands a prompts drawer to the consolidator.
#[tokio::test]
async fn scoped_consolidation_never_reads_a_prompts_drawer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = open_handle("prompts-scoped", &dir).await;
    remember(
        &handle,
        "first stored user prompt about deploys",
        prompts(),
        0.5,
    )
    .await;
    remember(
        &handle,
        "second stored user prompt about deploys",
        prompts(),
        0.5,
    )
    .await;
    age_all(&handle, 30);
    let (consolidator, calls) = merging_consolidator();
    let cfg = DreamConfig::default();

    for room in [Some(prompts()), None] {
        let stats = consolidate_scoped(&handle, &cfg, room.clone(), 7, Some(consolidator.clone()))
            .await
            .expect("consolidate_scoped");
        assert_eq!(stats, RoomConsolidationStats::default(), "room {room:?}");
    }
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "consolidator was shown a prompt"
    );
    assert_eq!(handle.drawers.read().len(), 2);
}

/// The idle dream cycle's semantic pass skips the prompts room.
#[tokio::test]
async fn the_idle_semantic_pass_never_reads_a_prompts_drawer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = open_handle("prompts-idle", &dir).await;
    remember(
        &handle,
        "how do I rotate the staging api key",
        prompts(),
        0.7,
    )
    .await;
    remember(
        &handle,
        "summarise yesterday's incident timeline",
        prompts(),
        0.6,
    )
    .await;
    let (consolidator, calls) = merging_consolidator();
    let config = DreamConfig {
        // Keep dedup from removing either drawer before the semantic pass.
        dedup_threshold: 0.999,
        semantic: SemanticConsolidationConfig {
            enabled: true,
            ..Default::default()
        },
        ..DreamConfig::default()
    };
    let stats = Dreamer::with_consolidator(config, consolidator)
        .dream_cycle(&handle)
        .await
        .expect("dream_cycle");

    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "consolidator was shown a prompt"
    );
    assert_eq!(stats.semantically_consolidated, 0, "{stats:?}");
}

/// Dedup never merges a prompts drawer into a readable one, which would copy
/// the prompt's text into a drawer recall serves.
#[tokio::test]
async fn dedup_never_merges_a_prompts_drawer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = open_handle("prompts-dedup", &dir).await;
    let text = "Rust uses HNSW for vector search";
    remember(&handle, text, RoomType::Backend, 0.7).await;
    remember(&handle, text, prompts(), 0.6).await;
    let config = DreamConfig {
        semantic: SemanticConsolidationConfig {
            enabled: false,
            ..Default::default()
        },
        ..DreamConfig::default()
    };
    let stats = Dreamer::new(config)
        .dream_cycle(&handle)
        .await
        .expect("dream_cycle");

    assert_eq!(stats.merged, 0, "a prompts drawer was merged: {stats:?}");
    assert_eq!(handle.drawers.read().len(), 2);
}

/// The fading list `palace_dream` returns never previews a prompts drawer.
#[tokio::test]
async fn fading_never_surfaces_a_prompts_drawer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = open_handle("prompts-fading", &dir).await;
    remember(
        &handle,
        "an important design decision we made",
        RoomType::Backend,
        0.9,
    )
    .await;
    remember(
        &handle,
        "a stored prompt that is fading away",
        prompts(),
        0.9,
    )
    .await;
    age_all(&handle, 360);

    let fading = detect_fading(&handle, &FadingParams::default());
    let previews: Vec<&str> = fading.iter().map(|f| f.content_preview.as_str()).collect();
    assert_eq!(fading.len(), 1, "{previews:?}");
    assert!(
        !previews.iter().any(|p| p.contains("stored prompt")),
        "{previews:?}"
    );
}
