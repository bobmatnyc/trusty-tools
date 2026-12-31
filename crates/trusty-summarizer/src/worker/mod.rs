//! The converter worker: its wire format and the host-side process pool, and
//! the worker's own memory limit and watch for a dead host.
pub mod host;
mod memory;
pub mod memory_limit;
pub mod proto;
pub mod watch;

pub use host::{
    MISSING_FALLBACK, WORKER_ENV, WORKER_FORMATS, WorkerConverter, locate_worker,
    locate_worker_from, probe,
};
