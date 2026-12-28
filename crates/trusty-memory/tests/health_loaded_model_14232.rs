//! `memory.health` names the loaded model, and loads none (#14232).
//!
//! Why: its own test binary, because the shared embedder is one per process
//! and other tests load it.
//! Test: this file is the test.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_common::embedder::{Embedder, EmbedderIdentity};
use trusty_memory::AppState;
use trusty_memory::engine::retrieval::{seed_shared_embedder_with, shared_embedder_initialized};
use trusty_memory::transport::methods::health::{HealthQuery, health};

/// An embedder with a name that no configuration gives.
struct Named;

#[async_trait]
impl Embedder for Named {
    async fn embed_batch(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        Ok(vec![vec![0.0; 384]; texts.len()])
    }
    fn dimension(&self) -> usize {
        384
    }
    fn identity(&self) -> Option<EmbedderIdentity> {
        Some(EmbedderIdentity::new("model-under-test", 384, true))
    }
}

async fn body(state: &AppState) -> Value {
    health(state, HealthQuery::default())
        .await
        .expect("the cheap health path never fails")
}

/// Why: doctor needs the model that answers. The configured one is not proof,
/// and a health call that loaded a model would cost seconds.
/// What: before a load the field is there and `null`, and nothing was loaded.
/// After it the loaded model is named. The text index is `off` both times.
#[tokio::test]
async fn health_names_the_loaded_model_and_loads_none() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = AppState::new(tmp.path().to_path_buf());

    let cold = body(&state).await;
    assert_eq!(cold.get("embedder"), Some(&Value::Null), "{cold:#}");
    assert_eq!(cold["text_index"], json!({ "state": "off", "missing": 0 }));
    assert!(!shared_embedder_initialized(), "health loaded a model");

    seed_shared_embedder_with(Arc::new(Named));
    let warm = body(&state).await;
    assert_eq!(
        warm["embedder"],
        json!({ "model": "model-under-test", "precision": "int8", "dimension": 384 })
    );
    assert_eq!(warm["text_index"]["state"], "off");
}
