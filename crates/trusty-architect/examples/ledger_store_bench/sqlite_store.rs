//! The ledger state in a SQLite file, behind the `TokenStore` trait.
//!
//! Why: one of the two database candidates for the ledger state; the bench
//! compares it with the v1 JSON store on the same trait.
//! What: three `WITHOUT ROWID` tables, so each is one B-tree clustered on
//! its key and needs no second index: `files(path, entry)` with the entry's
//! v1 JSON object, `rows(key, counts)` with the counts as packed
//! little-endian `i64`s (the same bytes the redb store keeps), and
//! `meta(k, v)` holding `v`. WAL journal; `synchronous=FULL` and
//! `fullfsync=ON` so a commit is as durable as the JSON store's fsync and
//! redb's default commit. The page cache is set explicitly, the same budget
//! as the redb store's. A save is one transaction of upserts and deletes.
//! Test: run time; the bench exits 1 when the round trip differs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension as _};
use trusty_architect::tasks::track::token_store::{
    STATE_V, StateView, TokenState, TokenStore, TokenStoreError,
};

use crate::synth::{DocBuilder, Known, db_err, poisoned, unpack};

const SCHEMA: &str = "PRAGMA synchronous=FULL;
PRAGMA fullfsync=ON;
PRAGMA checkpoint_fullfsync=ON;
CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS files(path TEXT PRIMARY KEY, entry TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS rows(key TEXT PRIMARY KEY, counts BLOB NOT NULL) WITHOUT ROWID;";

const PUT_FILE: &str = "INSERT INTO files(path, entry) VALUES (?1, ?2) \
    ON CONFLICT(path) DO UPDATE SET entry = excluded.entry";
const PUT_ROW: &str = "INSERT INTO rows(key, counts) VALUES (?1, ?2) \
    ON CONFLICT(key) DO UPDATE SET counts = excluded.counts";
const PUT_V: &str =
    "INSERT INTO meta(k, v) VALUES ('v', ?1) ON CONFLICT(k) DO UPDATE SET v = excluded.v";

/// A SQLite-backed ledger state store. The connection sits behind a mutex
/// because `TokenStore` is `Sync` and a `Connection` is not.
pub struct SqliteStore {
    path: PathBuf,
    conn: Mutex<Connection>,
    known: Mutex<Known>,
}

impl SqliteStore {
    /// Opens (or creates) the database at `path` in WAL mode, with a page
    /// cache of `cache_bytes` (`PRAGMA cache_size` in KiB, negative).
    ///
    /// # Errors
    /// The file cannot be opened, WAL cannot be set, or the schema fails.
    pub fn open(path: &Path, cache_bytes: usize) -> Result<Self, TokenStoreError> {
        let conn = Connection::open(path).map_err(db_err)?;
        let mode: String = conn
            .pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))
            .map_err(db_err)?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(TokenStoreError::Io(format!(
                "journal_mode is {mode}, not wal"
            )));
        }
        let kib = i64::try_from(cache_bytes / 1024).map_err(db_err)?;
        conn.pragma_update(None, "cache_size", -kib)
            .map_err(db_err)?;
        conn.execute_batch(SCHEMA).map_err(db_err)?;
        Ok(Self {
            path: path.to_owned(),
            conn: Mutex::new(conn),
            known: Mutex::new(Known::default()),
        })
    }
}

/// Why: SQLite's equivalent of redb's compaction, so the three sizes are
/// read the same way: closed, with free pages and the WAL folded away.
/// What: opens the closed database at `path`, runs `VACUUM` and
/// `wal_checkpoint(TRUNCATE)`, and closes it (the last close removes the
/// WAL and shared-memory files).
///
/// # Errors
/// The file cannot be opened or a statement fails.
pub fn compact(path: &Path) -> Result<(), TokenStoreError> {
    let conn = Connection::open(path).map_err(db_err)?;
    conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
        .map_err(db_err)?;
    conn.close().map_err(|(_, e)| db_err(e))
}

impl TokenStore for SqliteStore {
    fn location(&self) -> &Path {
        &self.path
    }

    fn load(&self) -> Result<Option<TokenState>, TokenStoreError> {
        let mut conn = self.conn.lock().map_err(poisoned)?;
        // One read transaction: the files and the rows are one snapshot.
        let tx = conn.transaction().map_err(db_err)?;
        let v: Option<i64> = tx
            .query_row("SELECT v FROM meta WHERE k = 'v'", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        let Some(v) = v else { return Ok(None) };
        if v != STATE_V {
            return Err(TokenStoreError::Version {
                path: self.path.display().to_string(),
                found: v.to_string(),
            });
        }
        let mut known = self.known.lock().map_err(poisoned)?;
        let prime = known.needs_prime();
        if prime {
            known.reset();
        }
        let mut doc = DocBuilder::new(0);
        {
            let mut stmt = tx
                .prepare_cached("SELECT path, entry FROM files")
                .map_err(db_err)?;
            let mut rs = stmt.query([]).map_err(db_err)?;
            while let Some(row) = rs.next().map_err(db_err)? {
                let k = row.get_ref(0).map_err(db_err)?.as_str().map_err(db_err)?;
                let e = row.get_ref(1).map_err(db_err)?.as_str().map_err(db_err)?;
                doc.push(k, e)?;
                if prime {
                    known.note_file(k, e.as_bytes());
                }
            }
        }
        let mut out = BTreeMap::new();
        {
            let mut stmt = tx
                .prepare_cached("SELECT key, counts FROM rows")
                .map_err(db_err)?;
            let mut rs = stmt.query([]).map_err(db_err)?;
            while let Some(row) = rs.next().map_err(db_err)? {
                let k = row.get_ref(0).map_err(db_err)?.as_str().map_err(db_err)?;
                let c = row.get_ref(1).map_err(db_err)?.as_blob().map_err(db_err)?;
                out.insert(k.to_owned(), unpack(c, &self.path)?);
                if prime {
                    known.note_row(k, c);
                }
            }
        }
        tx.commit().map_err(db_err)?;
        let st = doc.finish(out, &self.path)?;
        if prime {
            known.mark_synced();
        }
        Ok(Some(st))
    }

    fn save(&mut self, state: StateView<'_>) -> Result<(), TokenStoreError> {
        let mut conn = self.conn.lock().map_err(poisoned)?;
        let mut known = self.known.lock().map_err(poisoned)?;
        let plan = known.plan(state)?;
        let tx = conn.transaction().map_err(db_err)?;
        if plan.clear {
            tx.execute_batch("DELETE FROM files; DELETE FROM rows;")
                .map_err(db_err)?;
        }
        {
            let mut put = tx.prepare_cached(PUT_FILE).map_err(db_err)?;
            for (k, v, _) in &plan.put_files {
                put.execute((k.as_str(), v.as_str())).map_err(db_err)?;
            }
            let mut del = tx
                .prepare_cached("DELETE FROM files WHERE path = ?1")
                .map_err(db_err)?;
            for k in &plan.del_files {
                del.execute((k.as_str(),)).map_err(db_err)?;
            }
            let mut put = tx.prepare_cached(PUT_ROW).map_err(db_err)?;
            for (k, v, _) in &plan.put_rows {
                put.execute((k.as_str(), v.as_slice())).map_err(db_err)?;
            }
            let mut del = tx
                .prepare_cached("DELETE FROM rows WHERE key = ?1")
                .map_err(db_err)?;
            for k in &plan.del_rows {
                del.execute((k.as_str(),)).map_err(db_err)?;
            }
            tx.execute(PUT_V, (STATE_V,)).map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        known.commit(plan);
        Ok(())
    }
}
