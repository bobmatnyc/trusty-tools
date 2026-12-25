pub mod bm25;
// #13137: blocking filesystem work under a deadline and a thread cap.
pub mod bounded_io;
// #6581: the one owner of the chunk-id grammar (build / validate / parse).
pub mod chunk_id;
pub mod chunker;
pub mod classifier;
// #13170: download a dataless file on a thread allowed to materialize it.
pub mod cloud_fetch;
// #13137: cloud-only (dataless) file detection for the walker and reads.
pub mod cloud_file;
#[cfg(feature = "clustering")]
pub mod concept_cluster;
pub mod corpus;
pub mod corpus_recovery;
pub mod embed;
// #10664: embedder identity stamp and its load-time comparison.
pub mod embedder_identity;
// #6524: the embedding pause gate and the per-index file-change feed.
pub mod embed_pause;
pub mod entity;
pub mod extract;
pub mod file_events;
pub mod git;
// #7434: the multi-root index root table and its corpus-path encoding.
pub mod index_roots;
pub mod indexer;
// #14194: the Tantivy word index, off unless the daemon's setting asks for it.
pub mod lexical;
pub mod memguard;
mod memguard_enforce;
pub mod memory_policy;
pub mod migration;
pub mod mmr;
pub mod ner;
// #10110: the stored keys one batch removal selects.
pub(crate) mod path_selection;
pub mod project_config;
// #9169: the canonical project→index map, `project-map.toml`.
pub mod profile;
pub mod project_map;
pub mod project_map_io;
pub mod redb_migrate;
pub mod registry;
pub mod repo_config;
pub mod scip_ingest;
pub mod search;
pub mod sops;
pub mod store;
pub mod store_config;
pub mod symbol_graph;
pub mod vector_off;

pub use chunker::{chunk_ast, chunk_text, ChunkType, RawChunk};
pub use classifier::{QueryClassifier, QueryIntent};
pub use embed::{Embedder, FastEmbedder};
pub use entity::{extract_entities, EdgeKind, EntityExtractor, EntityType, RawEntity};
pub use extract::{
    extract_text, is_extractable_ext, read_content, ExtractError, Extracted, MAX_OFFICE_FILE_BYTES,
};
pub use indexer::{CodeChunk, CodeIndexer};
pub use memory_policy::{
    resolve_coreml_batch_size, resolve_coreml_tripwire_mb, MemoryPolicy, MemoryTier,
};
pub use mmr::{cosine_similarity, mmr_rerank};
pub use registry::{IndexHandle, IndexId, IndexRegistry, WalkDiagnostics};
pub use scip_ingest::{CodeEntityIndex, ScipEdge, ScipEntityRef, ScipIndex};
pub use symbol_graph::{SymbolGraph, SymbolNode};
