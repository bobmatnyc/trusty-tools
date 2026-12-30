//! What a Drive import says about itself. #14482
//!
//! Why: the screen of a run can be kept or shown, a file name in it would be
//! a private fact; the owner still has to see which files a run means.
//! What: [`Report`] is numbers and fixed words, the reasons of the owner's
//! list among them. [`Rows`] is the list of files by name, written only to a
//! file the caller names, with mode 600.
//! The list of a whole dry run ends with a seal: the owner accepts that file,
//! and [`super::accepted`] checks it.
//! Test: `a_dry_run_counts_and_downloads_nothing`,
//! `the_private_list_names_every_file_and_is_private`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use chrono::SecondsFormat;
use trusty_gworkspace::api::drive_reader::DocKind;

use super::super::text::line;
use super::DriveError;
use super::select::{Found, UNSEEN};

/// The counts of one run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Report {
    pub dry_run: bool,
    /// The own files of the window.
    pub files: usize,
    /// Left out by the owner's list or an unseen folder, by reason.
    pub out: BTreeMap<String, usize>,
    /// Files that got a new entry, or would get one.
    pub new: usize,
    /// Files whose entry got their new text, or would get it.
    pub changed: usize,
    /// Files whose entry is as it should be.
    pub present: usize,
    /// The new and changed files by sort.
    pub kinds: BTreeMap<DocKind, usize>,
    /// Files that cannot be an entry, by reason.
    pub held: BTreeMap<&'static str, usize>,
    /// Files that failed at Google and may work another time.
    pub failed: usize,
    /// Entries left alone, by reason.
    pub left: BTreeMap<&'static str, usize>,
    /// Slices of the listing that cannot be shown to be whole.
    pub incomplete: usize,
    /// The numbers of the list's lines that match no folder.
    pub unmatched: Vec<usize>,
    /// The name of the undo list, once an entry was written.
    pub undo: Option<String>,
    /// Files left out now whose entry of an earlier run stands.
    pub standing: usize,
    /// Files that the accepted list does not take.
    pub later: usize,
    /// The start of the seal of the list this dry run wrote, or of the one
    /// this run was given.
    pub seal: Option<String>,
}

impl Report {
    /// Whether every file of the window is accounted for.
    pub(crate) fn is_whole(&self) -> bool {
        self.incomplete == 0 && self.unmatched.is_empty() && self.failed == 0
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match (self.dry_run, self.is_whole()) {
            (true, true) => "dry run, nothing was opened or written",
            (true, false) => "dry run, nothing was opened or written; NOT COMPLETE",
            (false, true) => "done",
            (false, false) => "NOT COMPLETE",
        };
        writeln!(f, "okg import-drive: {state}")?;
        let out: usize = self.out.values().sum();
        writeln!(
            f,
            "files: found={} left_out={out} taken={}",
            self.files,
            self.files - out
        )?;
        write!(
            f,
            "entries: new={} changed={} present={} held={} failed={} left_alone={}",
            self.new,
            self.changed,
            self.present,
            self.held.values().sum::<usize>(),
            self.failed,
            self.left.values().sum::<usize>()
        )?;
        for (kind, n) in &self.kinds {
            write!(f, "\nto import: {n} {}", kind.as_str())?;
        }
        for (reason, n) in &self.out {
            write!(f, "\nleft out: {n} files, {reason}")?;
        }
        for (reason, n) in &self.held {
            write!(f, "\nheld: {n} files, {reason}")?;
        }
        for (reason, n) in &self.left {
            write!(f, "\nleft alone: {n} entries, {reason}")?;
        }
        if self.standing > 0 {
            write!(f, "\nleft out, but an entry stands: {}", self.standing)?;
        }
        if self.later > 0 {
            let n = self.later;
            write!(f, "\nnot in the accepted list, for the next dry run: {n}")?;
        }
        let pdf = self.kinds.get(&DocKind::Pdf);
        if let Some(n) = pdf.filter(|_| self.dry_run) {
            write!(
                f,
                "\nnot known before the import: which of the {n} pdf files are scans"
            )?;
        }
        if self.out.get(UNSEEN).is_some_and(|n| n * 10 > self.files) {
            write!(
                f,
                "\nwarning: more than 10 percent of the files are in folders that do not lead to \
                 the top of the own Drive"
            )?;
        }
        if self.incomplete > 0 {
            write!(f, "\nincomplete slices: {}", self.incomplete)?;
        }
        if !self.unmatched.is_empty() {
            let lines: Vec<String> = self.unmatched.iter().map(usize::to_string).collect();
            write!(
                f,
                "\nlisted folders that match nothing: lines {}",
                lines.join(", ")
            )?;
        }
        if let Some(seal) = &self.seal {
            let what = match self.dry_run {
                true => "the list to accept",
                false => "the accepted list",
            };
            write!(f, "\n{what}: {seal}")?;
        }
        if let Some(name) = &self.undo {
            write!(f, "\nto take this run back: --undo {name}")?;
        }
        Ok(())
    }
}

/// The first line of a private list.
pub(super) const HEAD: &str = "state\treason\tsort\tchanged\tid\tfolder-id\tfolder\tname\n";
/// The first word of the last line of a sealed list.
pub(super) const SEAL: &str = "seal\t";
/// The state of a file that would get, gets or has an entry.
pub(super) const TAKEN: [&str; 3] = ["new", "changed", "present"];
/// The state of a left-out file whose entry of an earlier run stands.
pub(super) const STANDS: &str = "left-out-entry-stands";

/// The seal of the list `text` made for `made_for`: the assistant, the
/// account and the leave-out list.
pub(super) fn seal_of(text: &str, made_for: &str) -> String {
    super::super::sha256(&format!("{made_for}\n{text}"))
}

/// The private list: one line per file, with what became of it.
pub(super) struct Rows {
    file: Option<File>,
    text: String,
}

impl Rows {
    /// Make the file at `path` before anything else, so a run never ends
    /// without the list it was asked for.
    ///
    /// # Errors
    /// `ListFile` when it cannot be made, or something else stands there.
    pub(super) fn open(path: Option<&Path>, dry: bool) -> Result<Rows, DriveError> {
        let file = path.map(|p| Rows::make(p, dry)).transpose();
        Ok(Rows {
            file: file.map_err(|_| DriveError::ListFile)?,
            text: HEAD.into(),
        })
    }

    /// Why: the file of a stopped run must not stand in the way of the same
    /// command, and any other file, the leave-out list first of all, must not
    /// be overwritten. A sealed list gives way to a dry run only: a real run
    /// must not write over the list it was given.
    fn make(path: &Path, dry: bool) -> std::io::Result<File> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let mut old = Vec::new();
        Read::by_ref(&mut file).read_to_end(&mut old)?;
        let last = old.split_inclusive(|b| *b == b'\n').next_back();
        let sealed = last.is_some_and(|l| l.starts_with(SEAL.as_bytes()));
        let own = old.starts_with(HEAD.as_bytes()) && (dry || !sealed);
        if !old.is_empty() && !own {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.set_len(0)?;
        file.rewind()?;
        Ok(file)
    }

    pub(super) fn add(&mut self, state: &str, reason: &str, found: &Found) {
        if self.file.is_none() {
            return;
        }
        let item = &found.item;
        let name = line(&item.name);
        let folder = line(&found.folder);
        let parent = item.parent.as_deref().unwrap_or_default();
        let kind = item.kind.map_or("folder", DocKind::as_str);
        let at = item.modified.to_rfc3339_opts(SecondsFormat::Secs, true);
        let id = &item.id;
        self.text.push_str(&format!(
            "{state}\t{reason}\t{kind}\t{at}\t{id}\t{parent}\t{folder}\t{name}\n"
        ));
    }

    /// Write the list; also after a stop. With `made_for`, the list of a dry
    /// run that came to its end, it gets its seal, which is given back.
    pub(super) fn save(mut self, made_for: Option<&str>) -> Result<Option<String>, DriveError> {
        let Some(mut file) = self.file else {
            return Ok(None);
        };
        let seal = made_for.map(|m| seal_of(&self.text, m));
        if let Some(seal) = &seal {
            self.text.push_str(&format!("{SEAL}{seal}\n"));
        }
        file.write_all(self.text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|_| DriveError::ListFile)?;
        Ok(seal)
    }
}
