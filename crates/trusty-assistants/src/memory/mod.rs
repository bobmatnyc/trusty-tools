//! Code index storage and trusty-memory RPC contracts (#7360).
//! Explicit fact memory is daemon-owned; legacy local memory files are preserved on disk.
//! Test: `redb_usearch::tests` covers code index persistence; `checked_rpc::tests` covers RPC.
pub mod checked_rpc;
pub mod code_store;
pub mod embed;
pub mod redb_recovery;
pub mod redb_usearch;
pub mod scope;
pub mod store;
pub mod trusty_client;
pub use code_store::CodeStore;
pub use embed::{Embedder, FastEmbedder};
pub use redb_usearch::RedbUsearchStore;
pub use scope::{MemoryScope, MemoryScopeError};
pub use store::{MemoryResult, MemoryStore, Segment};
// #13059: `MemoryBackend`, its embedded-store fallback and `TrustyMemoryClient`
// are gone; `trusty_client` keeps only the daemon socket path.
