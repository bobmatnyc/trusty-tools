//! The folders as they will be after the steps so far.
//!
//! Why: whether a name is free depends on earlier steps: one may have taken it
//! and one may have freed it. Plan and apply must decide this the same way.
//! What: listings are read from disk on first use and then changed in memory.
//! Two names with one fold key are one name, on every volume.
//! Test: `apply_refuses_a_case_or_unicode_equal_destination`,
//! `a_name_freed_by_an_earlier_move_is_used`.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use crate::names::fold_key;

/// An entry of a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub name: String,
    /// A real folder; a symlink to one is not.
    pub is_dir: bool,
}

type Listing = HashMap<String, Vec<Entry>>;

/// See the module doc.
#[derive(Default)]
pub(crate) struct View {
    folders: HashMap<PathBuf, Listing>,
}

impl View {
    fn listing(&mut self, dir: &Path) -> io::Result<&mut Listing> {
        // Two lookups, because a failed read must not leave an empty listing.
        if !self.folders.contains_key(dir) {
            let mut listing = Listing::new();
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let is_dir = entry.file_type()?.is_dir();
                listing
                    .entry(fold_key(&name))
                    .or_default()
                    .push(Entry { name, is_dir });
            }
            self.folders.insert(dir.to_path_buf(), listing);
        }
        Ok(self.folders.entry(dir.to_path_buf()).or_default())
    }

    /// The entry of `dir` named `name`, or else one with an equal name.
    pub(crate) fn find(&mut self, dir: &Path, name: &str) -> io::Result<Option<Entry>> {
        let same = self.listing(dir)?.get(&fold_key(name));
        Ok(same.and_then(|entries| {
            entries
                .iter()
                .find(|e| e.name == name)
                .or_else(|| entries.first())
                .cloned()
        }))
    }

    /// Records a new entry; a new folder is empty.
    pub(crate) fn add(&mut self, dir: &Path, name: &str, is_dir: bool) -> io::Result<()> {
        self.listing(dir)?
            .entry(fold_key(name))
            .or_default()
            .push(Entry {
                name: name.to_string(),
                is_dir,
            });
        if is_dir {
            self.folders.insert(dir.join(name), Listing::new());
        }
        Ok(())
    }

    /// Records that an entry is gone.
    pub(crate) fn remove(&mut self, dir: &Path, name: &str) -> io::Result<()> {
        let key = fold_key(name);
        let listing = self.listing(dir)?;
        if let Some(entries) = listing.get_mut(&key) {
            entries.retain(|e| e.name != name);
            if entries.is_empty() {
                listing.remove(&key);
            }
        }
        Ok(())
    }
}

/// The folder and the name of a path, when both exist and the name is UTF-8.
pub(crate) fn split(path: &Path) -> Option<(&Path, &str)> {
    Some((path.parent()?, path.file_name()?.to_str()?))
}
