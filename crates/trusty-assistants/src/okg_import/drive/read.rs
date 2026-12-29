//! Goes through the selected files and writes their entries. #14482
//!
//! Why: one file must cost at most itself: it is counted and named in the
//! private list, and the run goes on until nothing more can be read.
//! What: [`Reading::all`] takes the files in their order. What the tree holds,
//! the accepted list, the size and the record of files that broke their
//! reader decide without a call. Then the file is asked for again, read, and
//! written. A dry run stops before the first call.
//! Test: `a_failed_file_is_counted_and_the_run_goes_on`,
//! `a_lost_sign_in_or_a_row_of_failures_stops_the_run`,
//! `a_file_that_broke_its_reader_is_not_opened_again`.

use chrono::SecondsFormat;
use trusty_gworkspace::api::drive_reader::{DocKind, DriveItem, MAX_CONTENT, ReadError};
use trusty_okf::import::documents::{Document, DocumentImport, State};

use super::super::{sha256, text};
use super::accepted::Verdict;
use super::extract::{NO_TEXT, TOO_LARGE, text_of};
use super::recheck::{ELSEWHERE, Now, Recheck};
use super::report::{Report, Rows, STANDS};
use super::select::Found;
use super::worker::{Bad, Reader};
use super::{DriveError, DriveSource};

/// So many failures in a row are no longer the fault of single files.
pub(super) const MOST_FAILURES: usize = 10;
/// The reason of a file that is gone when it is read.
const GONE: &str = "deleted since it was listed";
/// The reason of a file that broke its reader in an earlier run.
const BROKE: &str = "broke their reader before; --try-again opens them again";

/// One pass over the files.
pub(super) struct Reading<'a> {
    pub run: &'a mut DocumentImport,
    pub report: &'a mut Report,
    pub rows: &'a mut Rows,
    /// `None` in a dry run, which opens nothing.
    pub check: Option<Recheck<'a>>,
    pub reader: &'a Reader,
    /// Open files that broke their reader before.
    pub try_again: bool,
}

/// How one file went, for the count of failures in a row.
enum Step {
    /// No call was made for it.
    Quiet,
    Good,
    Failed,
}

impl Reading<'_> {
    /// Every file of `files`.
    ///
    /// # Errors
    /// Whatever ends the run; what was written stays.
    pub(super) async fn all(&mut self, files: &[Found]) -> Result<(), DriveError> {
        let mut in_a_row = 0;
        for found in files {
            match self.one(found).await? {
                Step::Quiet => {}
                Step::Good => in_a_row = 0,
                Step::Failed => in_a_row += 1,
            }
            if in_a_row >= MOST_FAILURES {
                return Err(DriveError::TooManyFailures);
            }
        }
        Ok(())
    }

    async fn one(&mut self, found: &Found) -> Result<Step, DriveError> {
        if let Some(reason) = &found.out {
            self.out(reason, found)?;
            return Ok(Step::Quiet);
        }
        let item = &found.item;
        // The reader gives a file no other form; a folder is none of them.
        let Some(kind) = item.kind else {
            return Ok(Step::Quiet);
        };
        let state = self.run.state(&item.id, &version(item))?;
        if !matches!(state, State::New | State::Changed) {
            self.count(state, kind, found);
            return Ok(Step::Quiet);
        }
        if self.closed(kind, found) {
            return Ok(Step::Quiet);
        }
        match self.check.as_ref().map(|c| c.accepted.verdict(item)) {
            None | Some(Verdict::Taken) => {}
            Some(Verdict::Moved) => {
                self.out(ELSEWHERE, found)?;
                return Ok(Step::Quiet);
            }
            Some(Verdict::Unknown) => {
                self.later(found);
                return Ok(Step::Quiet);
            }
        }
        let Some(check) = &mut self.check else {
            self.count(state, kind, found);
            return Ok(Step::Quiet);
        };
        let source = check.source;
        check.folders().await?;
        let item = match check.file(item).await {
            Ok(Now::Open(item)) => item,
            Ok(Now::Out(reason)) => {
                self.out(&reason, found)?;
                return Ok(Step::Good);
            }
            Ok(Now::Later) => {
                self.later(found);
                return Ok(Step::Good);
            }
            Err(e) => return self.missed(miss(e), found, item),
        };
        // It can have a new text since the listing, and so a new size.
        let found = &Found {
            item,
            ..found.clone()
        };
        if self.closed(kind, found) {
            return Ok(Step::Good);
        }
        match fetch(source, self.reader, &found.item, kind).await {
            Ok(doc) => {
                let state = self.run.apply(&doc, &version(&found.item))?;
                self.count(state, kind, found);
                Ok(Step::Good)
            }
            Err(why) => self.missed(why, found, &found.item),
        }
    }

    /// Whether it is known without opening it that the file gives no entry.
    fn closed(&mut self, kind: DocKind, found: &Found) -> bool {
        let item = &found.item;
        // Drive's size of a Google document is not the size of its export.
        let held = match item.size.filter(|_| kind.export().is_none()) {
            Some(0) => Some(NO_TEXT),
            Some(n) if n > MAX_CONTENT as u64 => Some(TOO_LARGE),
            _ => None,
        };
        if let Some(why) = held {
            self.hold(why, why, found);
            return true;
        }
        let broke = self.run.broke(&item.id, &version(item));
        if let Some(why) = broke.filter(|_| !self.try_again).map(String::from) {
            self.hold(BROKE, &why, found);
            return true;
        }
        false
    }

    /// Count a file that gave no document.
    fn missed(&mut self, why: Miss, found: &Found, item: &DriveItem) -> Result<Step, DriveError> {
        match why {
            Miss::Held(why) => {
                self.hold(why, why, found);
                Ok(Step::Good)
            }
            Miss::Broke(why) => {
                self.run.set_broke(&item.id, &version(item), why)?;
                self.hold(why, why, found);
                // A reader that breaks on every file is itself broken.
                Ok(Step::Failed)
            }
            Miss::Failed(e) => {
                self.report.failed += 1;
                self.rows.add("failed", &e.to_string(), found);
                Ok(Step::Failed)
            }
            Miss::Stop(e) => {
                self.rows.add("failed", &e.to_string(), found);
                Err(e)
            }
        }
    }

    /// Count a file that stays out, and say when an earlier run took it in.
    ///
    /// Test: `an_entry_of_a_file_that_is_left_out_now_is_reported`.
    fn out(&mut self, reason: &str, found: &Found) -> Result<(), DriveError> {
        *self.report.out.entry(reason.to_string()).or_default() += 1;
        let stands = self.run.stands(&found.item.id)?;
        self.report.standing += usize::from(stands);
        let state = if stands { STANDS } else { "left-out" };
        self.rows.add(state, reason, found);
        Ok(())
    }

    fn later(&mut self, found: &Found) {
        self.report.later += 1;
        self.rows.add("not-accepted", "", found);
    }

    fn hold(&mut self, why: &'static str, detail: &str, found: &Found) {
        *self.report.held.entry(why).or_default() += 1;
        self.rows.add("held", detail, found);
    }

    fn count(&mut self, state: State, kind: DocKind, found: &Found) {
        let (word, count) = match state {
            State::New => ("new", &mut self.report.new),
            State::Changed => ("changed", &mut self.report.changed),
            State::Present => ("present", &mut self.report.present),
            State::Left(why) => {
                *self.report.left.entry(why).or_default() += 1;
                self.rows.add("left-alone", why, found);
                return;
            }
        };
        *count += 1;
        if state != State::Present {
            *self.report.kinds.entry(kind).or_default() += 1;
        }
        self.rows.add(word, "", found);
    }
}

/// The version of a file: its time, and its name because a rename alone may
/// keep the time.
fn version(item: &DriveItem) -> String {
    let at = item.modified.to_rfc3339_opts(SecondsFormat::Millis, true);
    format!("{at}/{}", &sha256(&item.name)[..8])
}

/// Why a file gave no document.
enum Miss {
    /// It cannot become an entry in this version.
    Held(&'static str),
    /// It crashed its reader or got it killed.
    Broke(&'static str),
    /// Google did not give it this time.
    Failed(ReadError),
    /// No further read makes sense.
    Stop(DriveError),
}

/// What a failed call to Google means for the run.
fn miss(e: ReadError) -> Miss {
    match e {
        ReadError::Missing => Miss::Held(GONE),
        ReadError::TooLarge => Miss::Held(TOO_LARGE),
        // A server error on one export says nothing about the next one.
        ReadError::Limited(500..=599) => Miss::Failed(e),
        ReadError::SignIn | ReadError::Limited(_) => Miss::Stop(e.into()),
        ReadError::Refused | ReadError::Status(_) | ReadError::Network | ReadError::BadReply => {
            Miss::Failed(e)
        }
    }
}

/// Read one file and take its text out.
///
/// Test: `a_failed_file_is_counted_and_the_run_goes_on`,
/// `a_lost_sign_in_or_a_row_of_failures_stops_the_run`.
async fn fetch(
    source: &dyn DriveSource,
    reader: &Reader,
    item: &DriveItem,
    kind: DocKind,
) -> Result<Document, Miss> {
    let bytes = source.content(&item.id, kind).await.map_err(miss)?;
    let text = text_of(reader, kind, bytes)
        .await
        .map_err(|bad| match bad {
            Bad::Held(why) => Miss::Held(why),
            Bad::Broke(why) => Miss::Broke(why),
            Bad::NoReader => Miss::Stop(DriveError::NoReader),
        })?;
    Ok(Document {
        file: item.id.clone(),
        title: text::line(&item.name),
        kind: kind.as_str(),
        link: item.link.clone(),
        modified: item.modified,
        text,
    })
}
