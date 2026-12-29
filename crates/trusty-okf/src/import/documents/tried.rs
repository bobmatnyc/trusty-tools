//! Which documents broke their reader, by file and version. #14482
//!
//! Why: a file that crashes or outlasts its reader costs a minute each time;
//! it must not be opened again by every run.
//! What: one line per such file in `_sources/tried/<source>.jsonl`; the last
//! line of a file counts. A new version of the file is a new chance.
//! Test: `a_file_that_broke_its_reader_is_on_record_until_it_changes`.

use serde::{Deserialize, Serialize};

use super::*;
use crate::build::jsonl::read_journal;
use crate::bundle::paths::{append_line, confined_file};

#[derive(Serialize, Deserialize)]
struct Line {
    item: String,
    version: String,
    why: String,
}

fn rel(source: &str) -> String {
    format!("_sources/tried/{source}.jsonl")
}

/// The files on record. A damaged line only means that its file is opened
/// once more.
pub(super) fn read(
    root: &Path,
    source: &str,
) -> Result<HashMap<String, (String, String)>, OkfError> {
    if !root.exists() {
        return Ok(HashMap::new());
    }
    let list = read_journal::<Line>(&confined_file(root, &rel(source))?)?;
    let lines = list.records.into_iter();
    Ok(lines.map(|l| (l.item, (l.version, l.why))).collect())
}

impl DocumentImport {
    /// Why this version of `file` broke its reader in an earlier run.
    pub fn broke(&self, file: &str, version: &str) -> Option<&str> {
        let (at, why) = self.tried.get(file)?;
        (at == version).then_some(why.as_str())
    }

    /// Put on record that this version of `file` broke its reader. `why` is
    /// fixed words, never text of the file. Nothing in a dry run.
    ///
    /// # Errors
    /// A write failure.
    pub fn set_broke(&mut self, file: &str, version: &str, why: &str) -> Result<(), OkfError> {
        if self.out.is_none() || self.broke(file, version) == Some(why) {
            return Ok(());
        }
        let line = Line {
            item: file.into(),
            version: version.into(),
            why: why.into(),
        };
        let json = serde_json::to_string(&line).map_err(|e| bad_line(&e))?;
        append_line(&self.root, &rel(&self.store.id), &json)?;
        let known = (version.to_string(), why.to_string());
        self.tried.insert(file.into(), known);
        Ok(())
    }
}
