//! #12936: an opt-in per-index `extra_extensions` list admits file types the
//! built-in `SOURCE_EXTS` allow-list does not (the reported case: `.sql`).
//!
//! Why: `.sql` files were refused by the one admission check that the walk,
//! the watcher, `index-file` and reindex share, and no setting could add
//! them. Search found every call site of a database function but never its
//! `CREATE FUNCTION` definition.
//! What: one fixture tree holding a Rust file and a `.sql` file, pushed
//! through the walk, the reindex walk and prune, the watcher and pushed-write
//! admission, with and without the setting, and with the `extensions`
//! narrowing list set beside it.
//! Test: `cargo test -p trusty-search -- extra_extensions_12936`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::RwLock;

use super::orchestrator::collect_files_to_index;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::CodeIndexer;
use crate::service::index_admission::{self, apply_modified, Admission};
use crate::service::walker::{walk_source_files_with_options, WalkOptions};
use crate::service::write_admission::admits_pushed;
use crate::service::IndexedFiles;

const RUST: &str = "src/lib.rs";
const SQL: &str = "db/functions.sql";
const SQL_BODY: &str =
    "CREATE FUNCTION compute_invoice_total(id bigint) RETURNS numeric AS $$\n  SELECT 1;\n$$ LANGUAGE sql;\n";

/// A canonical temp root holding one Rust file and one `.sql` file.
fn tree() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    for (rel, content) in [(RUST, "pub fn kept() {}\n"), (SQL, SQL_BODY)] {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write");
    }
    (temp, root)
}

/// A handle over a fresh indexer with the given `extra_extensions` and
/// `extensions` lists.
fn handle(id: &str, root: &Path, extra: &[&str], narrow: &[&str]) -> IndexHandle {
    let indexer = Arc::new(RwLock::new(CodeIndexer::new(id, root)));
    let mut handle = IndexHandle::bare(IndexId::new(id), indexer, root.to_path_buf());
    handle.extra_extensions = extra.iter().map(|e| (*e).to_string()).collect();
    handle.extensions = narrow.iter().map(|e| (*e).to_string()).collect();
    handle
}

async fn indexed(indexer: &Arc<RwLock<CodeIndexer>>, rel: &str) -> bool {
    !indexer
        .read()
        .await
        .chunk_ids_for_file(rel)
        .await
        .is_empty()
}

/// Run every fixture file through the watcher's admission path.
async fn watch_all(handle: IndexHandle, root: &Path) -> Arc<IndexHandle> {
    let registry = IndexRegistry::new();
    let watched = registry.register(handle);
    let roots = crate::service::watch_roots::WatchedRoot::from_pair(root, root);
    let files = IndexedFiles::new();
    for rel in [RUST, SQL] {
        apply_modified(
            &registry,
            &watched.id,
            &root.join(rel),
            &roots,
            &watched.indexer,
            &files,
            None,
        )
        .await;
    }
    watched
}

/// AC1: the walker admits an extension named in `WalkOptions::extra_extensions`,
/// matched without case, and still refuses it when the list is empty.
#[test]
#[serial_test::parallel]
fn walker_admits_an_extra_extension_only_when_listed() {
    let (_temp, root) = tree();
    let plain = walk_source_files_with_options(&root, &WalkOptions::default()).files;
    assert!(plain.contains(&root.join(RUST)));
    assert!(!plain.contains(&root.join(SQL)), "default walk: {plain:?}");

    let opts = WalkOptions {
        extra_extensions: vec!["SQL".to_string()],
        ..WalkOptions::default()
    };
    let walked = walk_source_files_with_options(&root, &opts).files;
    assert!(walked.contains(&root.join(RUST)), "{walked:?}");
    assert!(walked.contains(&root.join(SQL)), "{walked:?}");
}

/// AC1, AC2 (reindex): the reindex walk of an index with `extra_extensions =
/// ["sql"]` collects the `.sql` file, and the reindex prune keeps its chunks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn reindex_walk_collects_and_keeps_an_extra_extension_file() {
    let (_temp, root) = tree();
    let store = tempfile::tempdir().expect("tempdir");
    let h = handle("x12936-reindex", &root, &["sql"], &[]);
    {
        let mut indexer = h.indexer.write().await;
        indexer.set_corpus_store(Arc::new(
            crate::core::corpus::CorpusStore::open(&store.path().join("i.redb")).expect("corpus"),
        ));
        indexer.index_file(SQL, SQL_BODY).await.expect("seed sql");
    }
    let handle = Arc::new(h);
    let walked = {
        let handle = Arc::clone(&handle);
        tokio::task::spawn_blocking(move || collect_files_to_index(&handle))
            .await
            .expect("walk")
    };
    assert!(walked.files.contains(&root.join(SQL)), "{:?}", walked.files);
    let hashes = Arc::new(dashmap::DashMap::new());
    super::prune::prune_deleted_files_from_staging(
        &handle,
        &walked.files,
        &walked.unread_paths,
        &root,
        &hashes,
        &handle.id,
    )
    .await;
    assert!(
        indexed(&handle.indexer, SQL).await,
        "#12936: reindex must keep an admitted .sql file"
    );
}

/// AC2 (watcher), AC3 (`add`): the watcher indexes the `.sql` file and a
/// pushed write of it is admitted when the index lists `sql`.
#[tokio::test]
#[serial_test::parallel]
async fn watcher_and_add_admit_an_extra_extension_file() {
    let (_temp, root) = tree();
    let pushed = handle("x12936-push", &root, &["sql"], &[]);
    assert_eq!(
        admits_pushed(&pushed, SQL, SQL_BODY.len()),
        Admission::Included
    );
    assert_eq!(
        index_admission::admits(&pushed, &root.join(SQL)),
        Admission::Included
    );

    let watched = watch_all(handle("x12936-watch", &root, &["sql"], &[]), &root).await;
    assert!(indexed(&watched.indexer, RUST).await);
    assert!(
        indexed(&watched.indexer, SQL).await,
        "#12936: the watcher must index an admitted .sql file"
    );
}

/// AC5: an index without the setting refuses `.sql` on every path, exactly as
/// before, and still admits its Rust file.
#[tokio::test]
#[serial_test::parallel]
async fn an_index_without_the_setting_still_refuses_sql() {
    let (_temp, root) = tree();
    let walker = handle("x12936-off-walk", &root, &[], &[]);
    let walked = index_admission::walk(&walker).files;
    assert_eq!(walked, vec![root.join(RUST)]);
    assert_eq!(
        admits_pushed(&walker, SQL, SQL_BODY.len()),
        Admission::Excluded
    );

    let watched = watch_all(handle("x12936-off-watch", &root, &[], &[]), &root).await;
    assert!(indexed(&watched.indexer, RUST).await);
    assert!(!indexed(&watched.indexer, SQL).await);
}

/// AC6: the `extensions` narrowing list still restricts the admitted set when
/// `extra_extensions` is set beside it — `["rs"]` keeps `.sql` out, and
/// naming `sql` in both lists admits only the `.sql` file.
#[tokio::test]
#[serial_test::parallel]
async fn the_extensions_narrowing_list_still_restricts_extra_extensions() {
    let (_temp, root) = tree();
    let rust_only = handle("x12936-narrow-rs", &root, &["sql"], &["rs"]);
    assert_eq!(
        index_admission::walk(&rust_only).files,
        vec![root.join(RUST)]
    );
    assert_eq!(
        admits_pushed(&rust_only, SQL, SQL_BODY.len()),
        Admission::Excluded
    );
    let watched = watch_all(handle("x12936-narrow-w", &root, &["sql"], &["rs"]), &root).await;
    assert!(!indexed(&watched.indexer, SQL).await);

    let sql_only = handle("x12936-narrow-sql", &root, &["sql"], &["sql"]);
    assert_eq!(index_admission::walk(&sql_only).files, vec![root.join(SQL)]);
}

/// #12936: an extra extension does not bypass the name skips that follow the
/// extension check — a listed `lock` extension still leaves lock files out.
#[test]
#[serial_test::parallel]
fn an_extra_extension_does_not_bypass_name_skips() {
    let (_temp, root) = tree();
    std::fs::write(root.join("Cargo.lock"), "# lock\n").expect("write lock");
    let opts = WalkOptions {
        extra_extensions: vec!["lock".to_string()],
        ..WalkOptions::default()
    };
    let walked = walk_source_files_with_options(&root, &opts).files;
    assert!(!walked.contains(&root.join("Cargo.lock")), "{walked:?}");
}

/// #12936: a resumable reindex checkpoint is discarded when the extra
/// extensions change, and an index that sets none keeps its fingerprint.
#[test]
#[serial_test::parallel]
fn config_fingerprint_changes_only_when_extra_extensions_are_set() {
    let (_temp, root) = tree();
    let fp = |extra: &[&str]| {
        super::checkpoint::config_fingerprint(&handle("x12936-fp", &root, extra, &[]))
    };
    assert_eq!(fp(&[]), fp(&[]));
    assert_ne!(fp(&[]), fp(&["sql"]));
    assert_ne!(fp(&["sql"]), fp(&["psql"]));
}

/// #12936: `extra_extensions` survives an `indexes.toml` round trip, and an
/// entry written before the field existed loads with an empty list.
#[test]
#[serial_test::parallel]
fn extra_extensions_round_trip_through_indexes_toml() {
    use crate::service::persistence::{
        load_index_registry_at, save_index_registry_at, PersistedIndex,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("indexes.toml");
    std::fs::write(
        &path,
        "[[index]]\nid = \"legacy\"\nroot_path = \"/tmp/legacy\"\n",
    )
    .expect("write legacy");
    let legacy = load_index_registry_at(&path).expect("load legacy");
    assert!(legacy[0].extra_extensions.is_empty());

    let mut entry = PersistedIndex::new("sql-on", "/tmp/sql-on");
    entry.extra_extensions = vec!["sql".to_string()];
    save_index_registry_at(&path, &[entry]).expect("save");
    let loaded = load_index_registry_at(&path).expect("load");
    assert_eq!(loaded[0].extra_extensions, vec!["sql".to_string()]);
}
