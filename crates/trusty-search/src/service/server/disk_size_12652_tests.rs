//! #12652: the `/health` `disk_bytes` ticker must not walk the data directory.
//!
//! Why: the ticker walked the whole daemon data dir every 60 s. That tree holds
//! far more than index stores — leaked per-index directories that no registry
//! row names, and the python embedder's venv — so on a live host the walk
//! visited ~35k directories, ran past its 30 s budget on every pass, and stored
//! a truncated total.
//! What: drives `spawn_disk_size_ticker` against an isolated data dir seeded
//! with one registered index plus unregistered bulk, and asserts the stored
//! figure is exactly the registered index stores' bytes (both layouts).
//! Test: `disk_size_ticker_skips_unregistered_data_dir_content`,
//! `disk_size_ticker_counts_a_colocated_registered_store`.
//!
//! Isolation: each test points `TRUSTY_DATA_DIR` at a private tempdir and is
//! `#[serial_test::serial]` because that variable is shared process state.

use super::*;
use crate::core::registry::IndexRegistry;
use crate::service::persistence::{save_index_registry_at, PersistedIndex};
use std::path::Path;
use std::sync::atomic::Ordering;

/// Point `TRUSTY_DATA_DIR` at a fresh tempdir and write `entries` to its
/// `indexes.toml`. Keep the returned tempdir alive for the test's duration.
fn isolate_and_seed_toml(entries: &[PersistedIndex]) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    unsafe { std::env::set_var("TRUSTY_DATA_DIR", tmp.path()) };
    let path = crate::service::persistence::indexes_toml_path().expect("indexes_toml_path");
    save_index_registry_at(&path, entries).expect("seed indexes.toml");
    tmp
}

fn clear_env() {
    unsafe { std::env::remove_var("TRUSTY_DATA_DIR") };
}

/// Write `bytes` bytes to `dir/name`, creating `dir`.
fn write_file(dir: &Path, name: &str, bytes: usize) {
    std::fs::create_dir_all(dir).expect("create fixture dir");
    std::fs::write(dir.join(name), vec![b'x'; bytes]).expect("write fixture file");
}

/// Run the ticker's first pass and return the figure it stored.
///
/// The ticker's interval fires its first tick at once, so the first non-zero
/// store is the first pass. Bounded at 10 s.
async fn first_disk_bytes() -> u64 {
    let state = Arc::new(SearchAppState::new(IndexRegistry::new()));
    super::tickers::spawn_disk_size_ticker(Arc::clone(&state));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let bytes = state.disk_bytes.load(Ordering::Relaxed);
        if bytes != 0 || std::time::Instant::now() >= deadline {
            return bytes;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// #12652 — bytes no registry row names are not counted, and not walked.
///
/// Why: the defect. The data dir on the reporting host held ~34k leaked
/// `indexes/.tmp*` directories and a python venv with ~83k files; walking them
/// exceeded the 30 s budget every pass. Pre-fix the ticker walks the data-dir
/// root, so the leaked store and the venv land in the total and this fails.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn disk_size_ticker_skips_unregistered_data_dir_content() {
    const REGISTERED: usize = 1_000;
    let root = tempfile::tempdir().expect("index root");
    let data = isolate_and_seed_toml(&[PersistedIndex {
        id: "reg-12652".to_string(),
        root_path: root.path().to_path_buf(),
        ..Default::default()
    }]);
    let indexes = data.path().join("indexes");
    write_file(&indexes.join("reg-12652"), "index.redb", REGISTERED);
    // Unregistered bulk: a leaked test store and the embedder venv.
    write_file(&indexes.join(".tmpLeak12652"), "index.redb", 50_000);
    write_file(
        &data.path().join("py-embedder/venv/lib"),
        "torch.py",
        70_000,
    );

    let bytes = first_disk_bytes().await;
    clear_env();

    assert_eq!(
        bytes, REGISTERED as u64,
        "disk_bytes must be the registered index store only; a larger figure \
         means the ticker walked the data dir (#12652)"
    );
}

/// #12652 — the replacement source counts a colocated registered store.
///
/// Why: the replacement for the data-dir walk is the per-index footprint
/// `GET /indexes/:id/status` already reports (#4706), which includes
/// `<root>/.trusty-search/`. Pre-fix that directory sits outside the data dir,
/// so the ticker never counted it and this fails.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn disk_size_ticker_counts_a_colocated_registered_store() {
    const COLOCATED: usize = 3_000;
    let root = tempfile::tempdir().expect("index root");
    write_file(
        &root
            .path()
            .join(crate::service::colocated_storage::COLOCATED_DIR_NAME),
        "index.redb",
        COLOCATED,
    );
    let _data = isolate_and_seed_toml(&[PersistedIndex {
        id: "colocated-12652".to_string(),
        root_path: root.path().to_path_buf(),
        ..Default::default()
    }]);

    let bytes = first_disk_bytes().await;
    clear_env();

    assert_eq!(
        bytes, COLOCATED as u64,
        "disk_bytes must sum the registered index's colocated store (#12652)"
    );
}
