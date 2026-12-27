//! Asks again, right before a file is opened, whether it still may be.
//! #14482
//!
//! Why: hours can lie between the listing and the download of a file. In that
//! time its owner can move it into a folder that stays out, or rename such a
//! folder.
//! What: [`Recheck::folders`] reads the folders again after a fixed time and
//! stops the run when a folder of either list has another path.
//! [`Recheck::file`] asks for one file and judges it by the newest folders.
//! Test: `tests/recheck_tests.rs`.

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use trusty_gworkspace::api::drive_reader::{DriveItem, ReadError};

use super::accepted::{Accepted, Verdict};
use super::leave_out::LeaveOut;
use super::select::{Places, UNSEEN};
use super::{DriveError, DriveSource};

/// The reason of a file that is not where the owner saw it.
pub(super) const ELSEWHERE: &str = "changed-place";

/// What is to be done with a file now.
pub(super) enum Now {
    /// Open it; this is what it is now.
    Open(DriveItem),
    /// It stays out, for this reason.
    Out(String),
    /// The accepted list does not take it.
    Later,
}

pub(super) struct Recheck<'a> {
    pub source: &'a dyn DriveSource,
    /// The owner's address.
    pub me: &'a str,
    pub list: &'a mut LeaveOut,
    pub accepted: &'a Accepted,
    pub places: Places,
    /// The end of a listing of the folders, later than the end of the run.
    pub before: DateTime<Utc>,
    /// When the folders were read.
    pub seen: Instant,
    /// How long they are trusted.
    pub every: Duration,
}

impl Recheck<'_> {
    /// Read the folders again when their time is over.
    ///
    /// # Errors
    /// `Changed` when a listed folder is not where it was; a failed listing.
    /// Test: `a_folder_renamed_during_the_run_stops_it`,
    /// `the_folders_are_read_again_only_after_a_while`.
    pub(super) async fn folders(&mut self) -> Result<(), DriveError> {
        if self.seen.elapsed() < self.every {
            return Ok(());
        }
        let places = self.places.again(self.source, self.me, self.before).await?;
        places.mark(self.list);
        if !self.list.unmatched().is_empty() || self.accepted.moved(&places) > 0 {
            return Err(DriveError::Changed);
        }
        self.places = places;
        self.seen = Instant::now();
        Ok(())
    }

    /// Ask what `was` is now, and judge it again.
    ///
    /// # Errors
    /// The failed call.
    /// Test: `a_file_that_changed_its_place_is_not_opened`.
    pub(super) async fn file(&mut self, was: &DriveItem) -> Result<Now, ReadError> {
        let Some(item) = self.source.item(self.me, &was.id).await? else {
            return Ok(Now::Out(ELSEWHERE.into()));
        };
        let (folder, sure) = self.places.of(&item);
        if let Some(reason) = self.list.judge(&folder, sure) {
            return Ok(Now::Out(reason));
        }
        if !sure {
            return Ok(Now::Out(UNSEEN.into()));
        }
        Ok(match self.accepted.verdict(&item) {
            Verdict::Taken => Now::Open(item),
            Verdict::Moved => Now::Out(ELSEWHERE.into()),
            Verdict::Unknown => Now::Later,
        })
    }
}
