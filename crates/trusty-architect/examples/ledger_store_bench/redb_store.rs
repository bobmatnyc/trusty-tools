//! The ledger state in a redb file, behind the `TokenStore` trait.
//!
//! Why: one of the two database candidates for the ledger state; the bench
//! compares it with the v1 JSON store on the same trait.
//! What: three tables. `files` maps a transcript path to its entry's v1 JSON
//! object; `rows` maps a row key to its counts as packed little-endian
//! `i64`s; `meta` holds `v`. A path key is a B-tree lookup, so a sweep
//! rewrites only the entries it changed. A save commits one write
//! transaction with redb's default durability, `Durability::Immediate`
//! (the file is synced before commit returns). The page cache is set
//! explicitly, the same budget as the SQLite store's.
//! Test: run time; the bench exits 1 when the round trip differs.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use redb::{Database, ReadableDatabase as _, ReadableTable as _, TableDefinition, TableError};
use trusty_architect::tasks::track::token_store::{
    STATE_V, StateView, TokenState, TokenStore, TokenStoreError,
};

use crate::synth::{DocBuilder, Known, db_err, poisoned, unpack};

const FILES: TableDefinition<&str, &str> = TableDefinition::new("files");
const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rows");
const META: TableDefinition<&str, i64> = TableDefinition::new("meta");

/// A redb-backed ledger state store.
pub struct RedbStore {
    path: PathBuf,
    db: Database,
    known: Mutex<Known>,
}

impl RedbStore {
    /// Opens (or creates) the database at `path` with a page cache of
    /// `cache_bytes`. redb locks the file, so this store is its one writer.
    ///
    /// # Errors
    /// The file is not a redb database or cannot be opened.
    pub fn open(path: &Path, cache_bytes: usize) -> Result<Self, TokenStoreError> {
        let db = Database::builder()
            .set_cache_size(cache_bytes)
            .create(path)
            .map_err(db_err)?;
        Ok(Self {
            path: path.to_owned(),
            db,
            known: Mutex::new(Known::default()),
        })
    }
}

/// Why: a copy-on-write file keeps freed pages until compacted, so its
/// size is compared with the others only after [`Database::compact`].
/// What: opens the closed database at `path`, compacts it until redb
/// reports no further compaction (at most 16 passes), then closes it.
///
/// # Errors
/// The file cannot be opened or compaction fails.
pub fn compact(path: &Path, cache_bytes: usize) -> Result<(), TokenStoreError> {
    let mut db = Database::builder()
        .set_cache_size(cache_bytes)
        .create(path)
        .map_err(db_err)?;
    // Bounded: each pass reports whether it moved pages.
    for _ in 0..16 {
        if !db.compact().map_err(db_err)? {
            break;
        }
    }
    Ok(())
}

impl TokenStore for RedbStore {
    fn location(&self) -> &Path {
        &self.path
    }

    fn load(&self) -> Result<Option<TokenState>, TokenStoreError> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let meta = match txn.open_table(META) {
            Ok(t) => t,
            Err(TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(e) => return Err(db_err(e)),
        };
        let v = meta.get("v").map_err(db_err)?.map(|g| g.value());
        if v != Some(STATE_V) {
            return Err(TokenStoreError::Version {
                path: self.path.display().to_string(),
                found: v.map_or_else(|| "missing".to_owned(), |n| n.to_string()),
            });
        }
        let files = txn.open_table(FILES).map_err(db_err)?;
        let rows = txn.open_table(ROWS).map_err(db_err)?;
        let mut known = self.known.lock().map_err(poisoned)?;
        let prime = known.needs_prime();
        if prime {
            known.reset();
        }
        let mut doc = DocBuilder::new(0);
        for item in files.iter().map_err(db_err)? {
            let (k, v) = item.map_err(db_err)?;
            let (k, v) = (k.value(), v.value());
            doc.push(k, v)?;
            if prime {
                known.note_file(k, v.as_bytes());
            }
        }
        let mut out = std::collections::BTreeMap::new();
        for item in rows.iter().map_err(db_err)? {
            let (k, v) = item.map_err(db_err)?;
            let (k, v) = (k.value(), v.value());
            out.insert(k.to_owned(), unpack(v, &self.path)?);
            if prime {
                known.note_row(k, v);
            }
        }
        let st = doc.finish(out, &self.path)?;
        if prime {
            known.mark_synced();
        }
        Ok(Some(st))
    }

    fn save(&mut self, state: StateView<'_>) -> Result<(), TokenStoreError> {
        let mut known = self.known.lock().map_err(poisoned)?;
        let plan = known.plan(state)?;
        let txn = self.db.begin_write().map_err(db_err)?;
        if plan.clear {
            txn.delete_table(FILES).map_err(db_err)?;
            txn.delete_table(ROWS).map_err(db_err)?;
        }
        {
            let mut files = txn.open_table(FILES).map_err(db_err)?;
            for (k, v, _) in &plan.put_files {
                files.insert(k.as_str(), v.as_str()).map_err(db_err)?;
            }
            for k in &plan.del_files {
                files.remove(k.as_str()).map_err(db_err)?;
            }
            let mut rows = txn.open_table(ROWS).map_err(db_err)?;
            for (k, v, _) in &plan.put_rows {
                rows.insert(k.as_str(), v.as_slice()).map_err(db_err)?;
            }
            for k in &plan.del_rows {
                rows.remove(k.as_str()).map_err(db_err)?;
            }
            let mut meta = txn.open_table(META).map_err(db_err)?;
            meta.insert("v", STATE_V).map_err(db_err)?;
        }
        txn.commit().map_err(db_err)?;
        known.commit(plan);
        Ok(())
    }
}
