//! Which embedder produced a set of vectors (#12271).
//!
//! Why: two embedders can share a dimension and still produce vectors that
//! do not rank against each other (INT8 and fp32 MiniLM are both 384d), so a
//! store that checks only the dimension cannot see the change.
//! What: [`EmbedderIdentity`] names the model, dimension and precision;
//! [`crate::embedder::Embedder::identity`] reports it for a backend, and
//! [`fastembed_identity`] derives it from a fastembed model name.
//! Test: `fastembed_identity_splits_the_int8_suffix`,
//! `identity_round_trips_through_json`.

use serde::{Deserialize, Serialize};

/// Precision label for full-precision vectors.
pub const PRECISION_FP32: &str = "fp32";
/// Precision label for dynamically quantised vectors.
pub const PRECISION_INT8: &str = "int8";

/// The identity of the embedder that produced a set of vectors (#12271).
///
/// Why: a store stamps this when its vectors are built and compares it with
/// the running embedder at open.
/// What: `model` (`all-MiniLM-L6-v2`), `dimension` (384) and `precision`
/// (`fp32` or `int8`). Unknown fields are ignored on read, so a later binary
/// may add one without an older binary failing to read the stamp.
/// Test: `identity_round_trips_through_json`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EmbedderIdentity {
    pub model: String,
    pub dimension: usize,
    pub precision: String,
}

impl EmbedderIdentity {
    /// Build an identity; `quantized` maps to `int8`, otherwise `fp32`.
    pub fn new(model: impl Into<String>, dimension: usize, quantized: bool) -> Self {
        Self {
            model: model.into(),
            dimension,
            precision: if quantized {
                PRECISION_INT8
            } else {
                PRECISION_FP32
            }
            .to_string(),
        }
    }
}

impl std::fmt::Display for EmbedderIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {} {}d", self.model, self.precision, self.dimension)
    }
}

/// The identity of a fastembed model, from the name `FastEmbedder` reports.
///
/// Why: `FastEmbedder::model_name` folds the precision into the name
/// (`all-MiniLM-L6-v2-int8`); the identity keeps model and precision apart,
/// so a precision-only change is not read as a model change.
/// What: a trailing `-int8` becomes precision `int8` on the base model name;
/// any other name is `fp32` under its own name.
/// Test: `fastembed_identity_splits_the_int8_suffix`.
pub fn fastembed_identity(model_name: &str, dimension: usize) -> EmbedderIdentity {
    match model_name.strip_suffix("-int8") {
        Some(base) => EmbedderIdentity::new(base, dimension, true),
        None => EmbedderIdentity::new(model_name, dimension, false),
    }
}

/// The identity a `FastEmbedder` built in this process environment would report.
///
/// Why: `trusty-memory doctor` compares stamps without loading the model.
/// What: the model `TRUSTY_EMBEDDER_MODEL` selects (fp32 unless it asks for
/// int8), at [`super::EMBED_DIM`]. A primary model that fails to load and
/// falls back is not seen here; the loaded embedder's
/// [`super::Embedder::identity`] is authoritative.
/// Test: `configured_identity_follows_the_model_env`.
pub fn configured_fastembed_identity() -> EmbedderIdentity {
    let model = super::fast_embedder::resolve_default_embedding_model();
    fastembed_identity(
        super::fast_embedder::embedding_model_name(&model),
        super::EMBED_DIM,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fastembed_identity_splits_the_int8_suffix() {
        let q = fastembed_identity("all-MiniLM-L6-v2-int8", 384);
        assert_eq!(q, EmbedderIdentity::new("all-MiniLM-L6-v2", 384, true));
        let f = fastembed_identity("all-MiniLM-L6-v2", 384);
        assert_eq!(f.model, q.model, "one model, two precisions");
        assert_eq!(f.precision, PRECISION_FP32);
        assert_eq!(f.to_string(), "all-MiniLM-L6-v2 fp32 384d");
    }

    #[test]
    fn configured_identity_follows_the_model_env() {
        use super::super::test_env::{EnvVarGuard, env_lock};
        let _lock = env_lock();
        let int8 = {
            let _g = EnvVarGuard::apply("TRUSTY_EMBEDDER_MODEL", Some("int8"));
            configured_fastembed_identity()
        };
        let fp32 = {
            let _g = EnvVarGuard::apply("TRUSTY_EMBEDDER_MODEL", None);
            configured_fastembed_identity()
        };
        assert_eq!(int8.precision, PRECISION_INT8);
        assert_eq!(fp32.precision, PRECISION_FP32);
        assert_eq!(int8.model, fp32.model);
        assert_eq!(fp32.dimension, super::super::EMBED_DIM);
    }

    #[test]
    fn identity_round_trips_through_json() {
        let id = EmbedderIdentity::new("m", 384, true);
        let bytes = serde_json::to_vec(&id).expect("encode");
        let back: EmbedderIdentity = serde_json::from_slice(&bytes).expect("decode");
        assert_eq!(back, id);
        // A later field is ignored on read.
        let extra = br#"{"model":"m","dimension":384,"precision":"int8","x":1}"#;
        let read: EmbedderIdentity = serde_json::from_slice(extra).expect("decode extra");
        assert_eq!(read, id);
    }
}
