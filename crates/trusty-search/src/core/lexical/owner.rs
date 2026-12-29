//! One directory of word files belongs to one lane (#14194).
//!
//! Why: two lanes on one directory would commit into each other's files, and
//! then answer with chunks their own corpus does not hold. A relocated index
//! has two lanes for a while, and two ids can clean to one directory name.
//! What: [`word_dir`] names the directory by a hash of the exact id;
//! [`claim`] makes a lane the only one that opens it; [`dir_lock`] gives every
//! lane of a directory the same lock, so a new one waits for the old one's
//! last write.
//! Test: `core::lexical::tests_lane`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::lane::LexicalLane;

static LOCKS: Mutex<BTreeMap<PathBuf, Weak<Mutex<()>>>> = Mutex::new(BTreeMap::new());
static OWNERS: Mutex<BTreeMap<PathBuf, Weak<LexicalLane>>> = Mutex::new(BTreeMap::new());

/// `<data>/lexical/<hash of the id>`: ids that differ in any way, also only in
/// case or in a character the index directory's name leaves out, never share.
pub(super) fn word_dir(data: &Path, index_id: &str) -> PathBuf {
    let digest = Sha256::digest(index_id.as_bytes());
    let name: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    data.join("lexical").join(name)
}

/// The lock of `dir`, the same one for every lane that names it.
pub(super) fn dir_lock(dir: &Path) -> Arc<Mutex<()>> {
    let mut locks = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(dir).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(dir.to_path_buf(), Arc::downgrade(&lock));
    lock
}

/// Make `lane` the owner of its directory. `false` when another lane is, and
/// `take_over` is not asked for. Takes the old owner's `inner` lock, so with
/// `take_over` the caller must hold none.
pub(super) fn claim(lane: &Arc<LexicalLane>, take_over: bool) -> bool {
    let old = {
        let mut owners = OWNERS.lock().unwrap_or_else(PoisonError::into_inner);
        owners.retain(|_, owner| owner.strong_count() > 0);
        let old = owners.get(&lane.dir).and_then(Weak::upgrade);
        match &old {
            Some(owner) if Arc::ptr_eq(owner, lane) => return true,
            Some(_) if !take_over => return false,
            _ => owners.insert(lane.dir.clone(), Arc::downgrade(lane)),
        };
        old
    };
    if let Some(old) = old {
        old.give_way();
    }
    true
}

/// `lane` is closed for good; its directory is free.
pub(super) fn release(lane: &LexicalLane) {
    let mut owners = OWNERS.lock().unwrap_or_else(PoisonError::into_inner);
    let own = |owner: &Weak<LexicalLane>| std::ptr::eq(owner.as_ptr(), lane);
    if owners.get(&lane.dir).is_some_and(own) {
        owners.remove(&lane.dir);
    }
}

/// Close for good the lane that owns the word files of `index_id` under `data`,
/// and wait, at most `bound`, for whoever writes them. `false` when a writer was
/// still busy then.
///
/// Test: `a_delete_during_a_rolled_back_park_leaves_no_word_files`,
/// `a_delete_with_a_busy_word_writer_says_the_data_is_not_gone`.
pub(crate) async fn retire(data: &Path, index_id: &str, bound: Duration) -> bool {
    let dir = word_dir(data, index_id);
    let lock = dir_lock(&dir);
    let owner = {
        let owners = OWNERS.lock().unwrap_or_else(PoisonError::into_inner);
        owners.get(&dir).and_then(Weak::upgrade)
    };
    if let Some(lane) = owner {
        lane.retire();
    }
    let quiet = tokio::task::spawn_blocking(move || {
        drop(lock.lock().unwrap_or_else(PoisonError::into_inner));
    });
    matches!(tokio::time::timeout(bound, quiet).await, Ok(Ok(())))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// Also on a disk that ignores case.
    #[test]
    fn similar_ids_never_share_a_directory() {
        let ids = ["web app", "web_app", "web-app", "Web_App", "WEB_APP"];
        let dirs: BTreeSet<_> = ids
            .iter()
            .map(|id| {
                word_dir(Path::new("d"), id)
                    .to_string_lossy()
                    .to_lowercase()
            })
            .collect();
        assert_eq!(dirs.len(), ids.len());
    }
}
