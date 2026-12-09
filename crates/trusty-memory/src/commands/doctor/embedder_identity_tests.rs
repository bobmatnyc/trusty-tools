//! Tests for the #12271 doctor embedder-identity check.

use std::collections::HashSet;

use uuid::Uuid;

use super::*;
use crate::commands::doctor::CheckStatus;
use crate::engine::store::embedder_identity::IdentityCheck;
use crate::engine::store::vector::UsearchStore;

/// A unit vector along axis `i`.
fn axis(i: usize) -> Vec<f32> {
    let mut v = vec![0.0; 384];
    v[i] = 1.0;
    v
}

/// A palace dir under `root` whose vector store holds one row per entry of
/// `precisions` and, when `stamp` is set, that stamp.
async fn palace(
    root: &Path,
    id: &str,
    precisions: &[Option<&EmbedderIdentity>],
    stamp: Option<&EmbedderIdentity>,
) {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(
        dir.join("palace.json"),
        format!(r#"{{"id":"{id}","name":"{id}"}}"#),
    )
    .expect("palace.json");
    let store = UsearchStore::new(dir.join("index.usearch"), 384).expect("store");
    if let Some(s) = stamp {
        let drawer = Uuid::new_v4().to_string();
        let live: HashSet<String> = [drawer.clone()].into();
        store
            .replace_all_vectors(vec![(drawer, vec![axis(0)])], live, Some(s.clone()))
            .await
            .expect("stamp");
    }
    for (i, p) in precisions.iter().enumerate() {
        store
            .identity_gate()
            .record(IdentityCheck::Unknown, p.cloned().as_ref());
        store
            .upsert_chunks(Uuid::new_v4(), vec![axis(i + 1)])
            .await
            .expect("row");
    }
}

/// AC2 and AC3: doctor names each palace's status — match, mismatch,
/// unstamped — and mixed precision, and warns on the mismatch and the mix.
#[tokio::test]
async fn doctor_reports_identity_status_per_palace() {
    let root = tempfile::tempdir().expect("tmp");
    let fp32 = EmbedderIdentity::new("all-MiniLM-L6-v2", 384, false);
    let int8 = EmbedderIdentity::new("all-MiniLM-L6-v2", 384, true);
    let other = EmbedderIdentity::new("other-model", 384, false);
    palace(root.path(), "a-match", &[], Some(&fp32)).await;
    palace(root.path(), "b-other", &[], Some(&other)).await;
    palace(root.path(), "c-unstamped", &[None], None).await;
    palace(root.path(), "d-mixed", &[Some(&int8)], Some(&fp32)).await;

    let all_clear = embedder_identity_verdict(&root.path().join("missing"), &fp32);
    assert!(matches!(all_clear.status, CheckStatus::Pass));

    let r = embedder_identity_verdict(root.path(), &fp32);
    let detail = r.detail.clone().unwrap_or_default();
    assert!(matches!(r.status, CheckStatus::Warn), "{detail}");
    assert!(
        detail.contains("a-match: match [all-MiniLM-L6-v2 fp32 384d]"),
        "{detail}"
    );
    assert!(
        detail.contains("b-other: mismatch [other-model fp32 384d] (vector recall blocked"),
        "{detail}"
    );
    assert!(
        detail.contains("c-unstamped: unstamped; precision: unrecorded 1"),
        "{detail}"
    );
    assert!(
        detail.contains("d-mixed: match") && detail.contains("MIXED precision: fp32 1, int8 1"),
        "{detail}"
    );
}

/// An unstamped palace alone is reported and does not warn.
#[tokio::test]
async fn an_unstamped_palace_passes_and_is_named() {
    let root = tempfile::tempdir().expect("tmp");
    palace(root.path(), "only", &[None], None).await;
    let fp32 = EmbedderIdentity::new("all-MiniLM-L6-v2", 384, false);
    let r = embedder_identity_verdict(root.path(), &fp32);
    let detail = r.detail.clone().unwrap_or_default();
    assert!(matches!(r.status, CheckStatus::Pass), "{detail}");
    assert!(detail.contains("only: unstamped"), "{detail}");
}

/// AC3: a legacy palace (unrecorded rows, no stamp) that gains fp32 rows is
/// an unverifiable mix: named and warned, never read as healthy.
#[tokio::test]
async fn a_legacy_palace_with_new_fp32_rows_is_reported_as_mixed() {
    let root = tempfile::tempdir().expect("tmp");
    let fp32 = EmbedderIdentity::new("all-MiniLM-L6-v2", 384, false);
    palace(root.path(), "legacy", &[None, None, Some(&fp32)], None).await;
    let r = embedder_identity_verdict(root.path(), &fp32);
    let detail = r.detail.clone().unwrap_or_default();
    assert!(matches!(r.status, CheckStatus::Warn), "{detail}");
    assert!(
        detail.contains(
            "legacy: unstamped; MIXED precision (unverifiable: some rows record no \
             precision): fp32 1, unrecorded 2"
        ),
        "{detail}"
    );
}
