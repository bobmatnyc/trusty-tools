//! The undo list of a document run, the undo, and the removal of one entry.
//! #14482
//!
//! Why: every change of an import must be possible to take back from one
//! list, the removal of an entry whose file is left out now among them.
//! What: one [`UndoLine`] per change in `_sources/undo/<run>.jsonl`, on the
//! disk before the change. An undo changes an entry only while it still is as
//! the run left it.
//! Test: `an_undo_puts_every_byte_back`, `an_undo_stopped_at_any_step_goes_on`,
//! `a_removed_entry_comes_back_with_the_undo`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::*;
use crate::build::jsonl::read_journal;
use crate::bundle::ops::{self, OpKind, OpPlan};
use crate::bundle::paths::{append_line, confined_file, io_err};
use crate::format::hash::content_hash;
use crate::state::revisions::REVISIONS_REL;

/// The folder of the undo lists.
pub(super) const UNDO: &str = "_sources/undo";

/// What an undo did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Undone {
    /// Entries the run had made; they are gone.
    pub removed: usize,
    /// Entries that have their text of before the run again.
    pub restored: usize,
    /// Entries that already were as before the run.
    pub already: usize,
    /// Entries that somebody or a later run changed since; left alone.
    pub left: usize,
}

/// What [`DocumentImport::remove`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// The entry is gone; in a dry run, it could go.
    Done,
    /// There was none.
    NoEntry,
    /// The entry stays, for this reason: its text is not an import's own.
    Left(&'static str),
}

/// One line of an undo list: the entry before the write.
#[derive(Serialize, Deserialize)]
pub(super) struct UndoLine {
    pub(super) id: String,
    pub(super) item: String,
    /// The whole old file; `None` when there was none.
    pub(super) before: Option<String>,
    /// Whether the run took the entry away, as opposed to writing it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) removed: bool,
}

impl DocumentImport {
    /// Take back what the run `run` wrote; see the module doc.
    ///
    /// What: `None` when the bundle has no undo list of that name. An undo
    /// that was stopped goes on when it is asked for again.
    ///
    /// # Errors
    /// `Parse` for a damaged list, before any change; any write failure.
    /// Test: `an_undo_puts_every_byte_back`,
    /// `an_undo_leaves_later_changes_alone`.
    pub fn undo(&mut self, run: &str) -> Result<Option<Undone>, OkfError> {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if run.is_empty() || !run.bytes().all(plain) {
            return Ok(None);
        }
        let list = confined_file(&self.root, &undo_rel(run))?;
        if !list.exists() {
            return Ok(None);
        }
        let list = read_journal::<UndoLine>(&list)?;
        // A torn last line belongs to a write that never began.
        if list.malformed > usize::from(list.needs_newline) {
            return Err(OkfError::Parse {
                path: undo_rel(run).into(),
                line: None,
                message: "a line of the undo list is damaged".into(),
            });
        }
        let mut done = Undone::default();
        let mut seen = HashSet::new();
        // The first line of an entry holds its text of before the run.
        for line in list.records {
            if seen.insert(line.id.clone()) {
                self.undo_one(run, line, &mut done)?;
            }
        }
        Ok(Some(done))
    }

    /// The newest undo list whose name starts with `name`. #14462
    ///
    /// Why: a caller that lost the answer of a run must still find its name.
    /// Test: `an_undo_brings_every_person_back`.
    pub(in crate::import) fn last_run(&self, name: &str) -> Result<Option<String>, OkfError> {
        if !self.root.exists() {
            return Ok(None);
        }
        let folder = confined_file(&self.root, UNDO)?;
        let failed = |e| io_err(&folder, e);
        let all = match std::fs::read_dir(&folder) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            all => all.map_err(failed)?,
        };
        let mut newest = None;
        for entry in all {
            let entry = entry.map_err(failed)?;
            let file = entry.file_name().to_string_lossy().into_owned();
            let run = file.strip_suffix(".jsonl");
            if let Some(run) = run.filter(|r| r.starts_with(name)) {
                let at = entry.metadata().and_then(|m| m.modified());
                newest = newest.max(Some((at.map_err(failed)?, run.to_string())));
            }
        }
        Ok(newest.map(|(_, run)| run))
    }

    fn undo_one(&mut self, run: &str, line: UndoLine, done: &mut Undone) -> Result<(), OkfError> {
        let cid = ConceptId::parse(&line.id)?;
        let disk = self.bytes(&line.id)?;
        let before = line.before.map(String::into_bytes);
        // The undo of a removal makes the item an imported one again.
        let after = match line.removed {
            true => ItemStatus::Ingested,
            false => ItemStatus::Tombstoned,
        };
        if disk == before {
            done.already += 1;
            return self.mark(&line.item, after);
        }
        let own = self.lines.get(&line.id).and_then(|all| {
            let last = all.iter().rev().find(|l| l.run == run);
            last.map(|l| l.bytes.clone())
        });
        let hash = disk.as_deref().map(bytes_hash);
        let ours = match line.removed {
            true => disk.is_none(),
            false => own.is_some() && own == hash,
        };
        if !ours {
            done.left += 1;
            return Ok(());
        }
        let Some(Out { bundle, batch }) = &mut self.out else {
            return Ok(());
        };
        let file = cid.file_name();
        bundle.check_recovery(std::slice::from_ref(&file))?;
        let at = instant_string(&self.now);
        let mut op = OpPlan::new(OpKind::Ingest, &at, IMPORT_ACTOR);
        let what = match &before {
            Some(old) => {
                // The old bytes are on record again as an import's own.
                let rev = RevisionLine {
                    id: line.id.clone(),
                    content: content_hash(&parse(&cid, old)?).as_str().to_string(),
                    bytes: bytes_hash(old),
                    op_kind: "ingest".into(),
                    now: at.clone(),
                    run: String::new(),
                    op: None,
                    step: None,
                    proven: Some(true),
                    origin: Some(revisions::ORIGIN_SOURCE.into()),
                };
                let value = serde_json::to_value(&rev).map_err(|e| bad_line(&e))?;
                op.append(REVISIONS_REL, value);
                done.restored += 1;
                "**Undo** the text of before an import is back in"
            }
            None => {
                done.removed += 1;
                "**Undo** the entry an import had made is gone:"
            }
        };
        op.file(&file, disk, before);
        batch.record(bundle, &file, &format!("{what} `{file}`"), &self.now, hash)?;
        let lock = bundle.write_lock()?;
        ops::run(bundle, op)?;
        drop(lock);
        failpoint("document-undone")?;
        self.mark(&line.item, after)
    }

    /// Say in the ledger whether the item is imported; one that is not is
    /// taken up again by a later import.
    fn mark(&mut self, item: &str, status: ItemStatus) -> Result<(), OkfError> {
        let record = self.ledger.get(item).cloned();
        match record.filter(|r| r.status != status) {
            Some(record) if self.out.is_some() => self.ledger.append(LedgerRecord {
                ingested_at: instant_string(&self.now),
                status,
                ..record
            }),
            _ => Ok(()),
        }
    }

    /// Whether the tree holds an entry for `file`, whoever wrote it last.
    ///
    /// # Errors
    /// A read failure in the bundle.
    pub fn stands(&self, file: &str) -> Result<bool, OkfError> {
        match self.known.get(file) {
            Some(id) => Ok(self.bytes(id)?.is_some()),
            None => Ok(false),
        }
    }

    /// Take the entry of `file` away; the undo of this run brings it back.
    ///
    /// # Errors
    /// Any write failure; the run must then end.
    /// Test: `a_removed_entry_comes_back_with_the_undo`,
    /// `a_removal_stopped_at_any_step_goes_on`.
    pub fn remove(&mut self, file: &str) -> Result<Removal, OkfError> {
        let Some(id) = self.known.get(file).cloned() else {
            return Ok(Removal::NoEntry);
        };
        let Some(bytes) = self.bytes(&id)? else {
            return Ok(Removal::NoEntry);
        };
        let hash = bytes_hash(&bytes);
        if let Err(why) = self.standing(&id, &hash) {
            return Ok(Removal::Left(why));
        }
        self.note(UndoLine {
            id: id.clone(),
            item: file.to_string(),
            before: Some(String::from_utf8_lossy(&bytes).into_owned()),
            removed: true,
        })?;
        // Before the entry goes: a gone entry with a live record would count
        // as removed by a person.
        self.mark(file, ItemStatus::Tombstoned)?;
        failpoint("document-removal")?;
        let Some(Out { bundle, batch }) = &mut self.out else {
            return Ok(Removal::Done);
        };
        let path = ConceptId::parse(&id)?.file_name();
        bundle.check_recovery(std::slice::from_ref(&path))?;
        let mut op = OpPlan::new(OpKind::Ingest, &instant_string(&self.now), IMPORT_ACTOR);
        op.file(&path, Some(bytes), None);
        let what = format!("**Remove** the entry of a file that is left out now: `{path}`");
        batch.record(bundle, &path, &what, &self.now, Some(hash))?;
        let lock = bundle.write_lock()?;
        ops::run(bundle, op)?;
        drop(lock);
        Ok(Removal::Done)
    }

    /// Put `line` on the disk, and tell the name of the list the first time.
    pub(super) fn note(&mut self, line: UndoLine) -> Result<(), OkfError> {
        let Some(Out { batch, .. }) = &self.out else {
            return Ok(());
        };
        let json = serde_json::to_string(&line).map_err(|e| bad_line(&e))?;
        self.wrote = true;
        append_line(&self.root, &undo_rel(batch.run()), &json)?;
        failpoint("document-undo-line")?;
        if let Some(tell) = self.tell.take() {
            tell(batch.run());
        }
        Ok(())
    }
}

/// Where the undo list of the run `run` stands in the bundle.
pub(super) fn undo_rel(run: &str) -> String {
    format!("{UNDO}/{run}.jsonl")
}
