//! The on-disk result cache.
//!
//! Why: a repeated file must cost nothing (plan section 1, step 5).
//!
//! What: one JSON file per key under `<dir>/v1/<first two hex>/<key>.json`.
//! The key is SHA-256 over the content hash, the converter name and the
//! output settings, so a changed file or a changed setting misses. Writes go
//! to a temporary file and are renamed into place, so concurrent writers and
//! a crash leave either the old entry or the new one. An unreadable or
//! corrupt entry counts as a miss and is overwritten. Converted text lives
//! beside the results as `<dir>/v1/text/<first two hex>/<key>.txt`.
//! #13630: `<dir>/v1/locks/<key>.lock` serializes the build of one key
//! ([`Cache::lock_key`]), and `<key>.queued` marks one queued background
//! build ([`Cache::mark_queued`]); `<key>.failed` records a failed build so
//! no new background build starts for a back-off ([`Cache::mark_failed`]).
//! Removing old entries is not done here.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::record::CachedResult;

const LAYOUT: &str = "v1";

/// A result cache rooted at one directory.
#[derive(Debug)]
pub struct Cache {
    dir: PathBuf,
    counter: AtomicU64,
}

impl Cache {
    /// Opens (creating) the cache under `root`.
    pub fn open(root: &Path) -> Result<Self> {
        let dir = root.join(LAYOUT);
        std::fs::create_dir_all(&dir).map_err(|e| Error::Cache {
            path: dir.clone(),
            message: e.to_string(),
        })?;
        Ok(Cache {
            dir,
            counter: AtomicU64::new(0),
        })
    }

    /// The cache key for a file.
    ///
    /// Postcondition: equal inputs give equal keys; a change to any input
    /// gives a different key (up to SHA-256 collisions).
    pub fn key(content_hash: &str, converter: &str, settings: &str) -> String {
        let mut h = Sha256::new();
        for part in [content_hash, converter, settings] {
            h.update((part.len() as u64).to_le_bytes());
            h.update(part.as_bytes());
        }
        hex(&h.finalize())
    }

    /// The stored result for `key`, if present and readable.
    pub fn get(&self, key: &str) -> Option<CachedResult> {
        let path = self.entry_path(key);
        let bytes = std::fs::read(&path).ok()?;
        match serde_json::from_slice(&bytes) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!(
                    "trusty-summarizer: warning: ignoring corrupt cache entry {}: {e}",
                    path.display()
                );
                None
            }
        }
    }

    /// Stores `result` under `key`.
    pub fn put(&self, key: &str, result: &CachedResult) -> Result<()> {
        let bytes = serde_json::to_vec(result).map_err(|e| Error::Cache {
            path: self.entry_path(key),
            message: e.to_string(),
        })?;
        self.write_atomic(&self.entry_path(key), &bytes)
    }

    /// The converted text stored under `key`, if present and UTF-8.
    pub fn get_text(&self, key: &str) -> Option<String> {
        let bytes = std::fs::read(self.text_path(key)).ok()?;
        String::from_utf8(bytes).ok()
    }

    /// Stores converted text under `key`.
    pub fn put_text(&self, key: &str, text: &str) -> Result<()> {
        self.write_atomic(&self.text_path(key), text.as_bytes())
    }

    fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let key = path.file_stem().and_then(|s| s.to_str()).unwrap_or("entry");
        let parent = path.parent().expect("entry has a parent");
        let fail = |e: &dyn std::fmt::Display| Error::Cache {
            path: path.to_path_buf(),
            message: e.to_string(),
        };
        std::fs::create_dir_all(parent).map_err(|e| fail(&e))?;
        let tmp = parent.join(format!(
            ".{key}.{}.{}.tmp",
            std::process::id(),
            self.counter.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&tmp, bytes).map_err(|e| fail(&e))?;
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            fail(&e)
        })
    }

    /// Holds the build of `key` for this caller alone (#13630).
    ///
    /// Why: two reads of one large document at once must make one model
    /// call, across threads and across processes.
    /// What: an exclusive `flock` on `<dir>/locks/<key>.lock`, blocking until
    /// any other holder releases it. The lock is released when the returned
    /// guard drops, also when its holder dies. The caller re-checks the cache
    /// after it returns.
    /// Test: `two_lock_holders_never_overlap`, `simultaneous_reads_make_one_model_call`.
    pub fn lock_key(&self, key: &str) -> Result<KeyLock> {
        use std::os::fd::AsRawFd;
        let path = self.lock_path(key, "lock");
        let fail = |e: &dyn std::fmt::Display| Error::Cache {
            path: path.clone(),
            message: e.to_string(),
        };
        std::fs::create_dir_all(path.parent().expect("lock has a parent")).map_err(|e| fail(&e))?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| fail(&e))?;
        loop {
            // SAFETY: `file` owns a valid descriptor for this call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(KeyLock { _file: file });
            }
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(fail(&e));
            }
        }
    }

    /// Marks a background build of `key` as queued; `false` when one is
    /// already queued and younger than `stale` (#13630).
    ///
    /// Why: a chat read with no summary queues one build, never one per read.
    /// What: creates `<dir>/locks/<key>.queued` exclusively. A marker older
    /// than `stale` is from a build that died, and is replaced.
    /// [`Cache::clear_queued`] removes it when the build ends.
    /// Test: `a_queued_build_is_queued_once`.
    pub fn mark_queued(&self, key: &str, stale: std::time::Duration) -> Result<bool> {
        let path = self.lock_path(key, "queued");
        let fail = |e: &dyn std::fmt::Display| Error::Cache {
            path: path.clone(),
            message: e.to_string(),
        };
        std::fs::create_dir_all(path.parent().expect("marker has a parent"))
            .map_err(|e| fail(&e))?;
        let create = || {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
        };
        match create() {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let age = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok());
                if age.is_some_and(|a| a < stale) {
                    return Ok(false);
                }
                let _ = std::fs::remove_file(&path);
                match create() {
                    Ok(_) => Ok(true),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                    Err(e) => Err(fail(&e)),
                }
            }
            Err(e) => Err(fail(&e)),
        }
    }

    /// Removes the queued-build marker of `key`, if any.
    pub fn clear_queued(&self, key: &str) {
        let _ = std::fs::remove_file(self.lock_path(key, "queued"));
    }

    /// Records that a build of `key` failed, with `why` (#13630).
    ///
    /// Why: a background build that fails cleared its queued marker, so every
    /// later chat read spawned another child for the same document version.
    /// What: writes `<dir>/locks/<key>.failed`; its mtime starts the back-off
    /// that [`Cache::failed_recently`] reads. Best effort, like the marker.
    /// Test: `a_failed_build_is_not_respawned_inside_the_back_off`.
    pub fn mark_failed(&self, key: &str, why: &str) {
        // #13630: the mtime is the back-off clock; the body is the last error.
        let path = self.lock_path(key, "failed");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, why);
    }

    /// The recorded failure of `key` when it is younger than `backoff`; an
    /// older record is removed (#13630).
    pub fn failed_recently(&self, key: &str, backoff: std::time::Duration) -> Option<String> {
        let path = self.lock_path(key, "failed");
        let age = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()?
            .elapsed()
            .unwrap_or_default();
        if age < backoff {
            return Some(std::fs::read_to_string(&path).unwrap_or_default());
        }
        let _ = std::fs::remove_file(&path);
        None
    }

    /// Removes the failed-build record of `key`, if any (#13630).
    pub fn clear_failed(&self, key: &str) {
        let _ = std::fs::remove_file(self.lock_path(key, "failed"));
    }

    fn lock_path(&self, key: &str, ext: &str) -> PathBuf {
        self.dir.join("locks").join(format!("{key}.{ext}"))
    }

    fn text_path(&self, key: &str) -> PathBuf {
        self.dir
            .join("text")
            .join(&key[..2])
            .join(format!("{key}.txt"))
    }

    fn entry_path(&self, key: &str) -> PathBuf {
        self.dir.join(&key[..2]).join(format!("{key}.json"))
    }
}

/// An exclusive hold on one cache key; released on drop (#13630).
#[derive(Debug)]
pub struct KeyLock {
    _file: std::fs::File,
}

/// Lowercase hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// `sha256:<hex>` of `bytes`.
pub fn content_hash(bytes: &[u8]) -> String {
    format!("sha256:{}", hex(&Sha256::digest(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_change_with_every_input() {
        let base = Cache::key("h", "direct", "{}");
        assert_eq!(base, Cache::key("h", "direct", "{}"));
        assert_ne!(base, Cache::key("h2", "direct", "{}"));
        assert_ne!(base, Cache::key("h", "other", "{}"));
        assert_ne!(base, Cache::key("h", "direct", "{\"a\":1}"));
        // Length prefixes keep part boundaries unambiguous.
        assert_ne!(Cache::key("ab", "c", ""), Cache::key("a", "bc", ""));
    }

    #[test]
    fn two_lock_holders_never_overlap() {
        // #13630: flock is per open file, so two holders in one process
        // exclude each other as two processes do.
        let tmp = tempfile::tempdir().unwrap();
        let cache = std::sync::Arc::new(Cache::open(tmp.path()).unwrap());
        let inside = std::sync::Arc::new(AtomicU64::new(0));
        let overlaps = std::sync::Arc::new(AtomicU64::new(0));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (cache, inside, overlaps) = (cache.clone(), inside.clone(), overlaps.clone());
                std::thread::spawn(move || {
                    for _ in 0..5 {
                        let _held = cache.lock_key("ab12").unwrap();
                        if inside.fetch_add(1, Ordering::SeqCst) != 0 {
                            overlaps.fetch_add(1, Ordering::SeqCst);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        inside.fetch_sub(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(overlaps.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_queued_build_is_queued_once() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache::open(tmp.path()).unwrap();
        let hour = std::time::Duration::from_secs(3600);
        assert!(cache.mark_queued("cd34", hour).unwrap());
        assert!(!cache.mark_queued("cd34", hour).unwrap());
        // A marker older than `stale` belongs to a build that died.
        assert!(
            cache
                .mark_queued("cd34", std::time::Duration::ZERO)
                .unwrap()
        );
        cache.clear_queued("cd34");
        assert!(cache.mark_queued("cd34", hour).unwrap());
    }

    #[test]
    fn content_hash_is_sha256() {
        assert_eq!(
            content_hash(b"abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
